use std::collections::VecDeque;
use std::io::{Cursor, Read};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use cosmic::iced::Color;
use cosmic::widget::icon;
use image::imageops::FilterType;
use image::{ImageFormat, ImageReader, Limits};
use tempfile::TempDir;
use ureq::Agent;

use crate::album_color::dominant_album_color;
use crate::model::{ArtworkKey, ArtworkSource};

const CACHE_CAPACITY: usize = 32;
const MAX_DOWNLOAD_BYTES: u64 = 8 * 1024 * 1024;
const MAX_INPUT_DIMENSION: u32 = 4096;
// The popup uses four times the panel icon size. 512 also covers HiDPI
// rendering, while using a quarter of the previous 1024px RGBA storage.
const MAX_OUTPUT_DIMENSION: u32 = 512;
const MAX_DECODE_ALLOCATION: u64 = 96 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15);
pub const RETRY_COOLDOWN: Duration = Duration::from_secs(30);

/// Cheap local-file identity, sampled only by background workers. The change
/// time and inode also detect same-sized rewrites and atomic replacements.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalArtworkVersion {
    device: u64,
    inode: u64,
    length: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl LocalArtworkVersion {
    pub fn read(path: &std::path::Path) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        Some(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            length: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

#[derive(Clone, Debug)]
pub struct PreparedArtwork {
    // Local source or normalized remote cache file; rendering uses the handle.
    pub path: PathBuf,
    pub handle: icon::Handle,
    pub color: Option<Color>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DownloadRequest {
    pub key: ArtworkKey,
    pub path: PathBuf,
}

#[derive(Clone, Debug)]
pub struct DownloadCompletion {
    pub key: ArtworkKey,
    pub result: Result<PreparedArtwork, String>,
}

#[derive(Clone, Debug)]
pub enum Resolution {
    Cached(PreparedArtwork),
    Download(DownloadRequest),
    Pending,
}

#[derive(Debug)]
struct CacheEntry {
    key: ArtworkKey,
    artwork: PreparedArtwork,
}

#[derive(Debug)]
pub struct ArtworkCache {
    directory: TempDir,
    entries: VecDeque<CacheEntry>,
    // One active job, with no queue of obsolete tracks. The window resolves
    // the latest source again after each completion (including failures).
    in_flight: Option<ArtworkKey>,
    failures: VecDeque<(ArtworkKey, Instant)>,
    next_file_id: u64,
}

impl ArtworkCache {
    pub fn new() -> Result<Self, String> {
        let directory = tempfile::Builder::new()
            .prefix("cosmic-now-playing-art-")
            .tempdir()
            .map_err(|error| format!("unable to create artwork cache: {error}"))?;
        Ok(Self {
            directory,
            entries: VecDeque::new(),
            in_flight: None,
            failures: VecDeque::new(),
            next_file_id: 0,
        })
    }

    pub fn retry_pending(&self, source: &ArtworkKey) -> bool {
        self.failures.iter().any(|(failed, _)| failed == source)
    }

    pub fn resolve(&mut self, source: &ArtworkKey) -> Resolution {
        self.resolve_at(source, Instant::now())
    }

    fn resolve_at(&mut self, source: &ArtworkKey, now: Instant) -> Resolution {
        if let Some(index) = self.entries.iter().position(|entry| &entry.key == source) {
            let entry = self.entries.remove(index).expect("cache entry exists");
            let artwork = entry.artwork.clone();
            self.entries.push_back(entry);
            return Resolution::Cached(artwork);
        }
        self.failures
            .retain(|(_, failed)| now.duration_since(*failed) < RETRY_COOLDOWN);
        if self.in_flight.is_some() || self.failures.iter().any(|(failed, _)| failed == source) {
            return Resolution::Pending;
        }
        self.in_flight = Some(source.clone());
        let path = self
            .directory
            .path()
            .join(format!("cover-{}.png", self.next_file_id));
        self.next_file_id = self.next_file_id.wrapping_add(1);
        Resolution::Download(DownloadRequest {
            key: source.clone(),
            path,
        })
    }

    pub fn complete(
        &mut self,
        completion: &DownloadCompletion,
        keep: bool,
    ) -> Option<PreparedArtwork> {
        self.complete_at(completion, keep, Instant::now())
    }

    fn complete_at(
        &mut self,
        completion: &DownloadCompletion,
        keep: bool,
        now: Instant,
    ) -> Option<PreparedArtwork> {
        if self.in_flight.as_ref() != Some(&completion.key) {
            return None;
        }
        self.in_flight = None;
        let Ok(artwork) = &completion.result else {
            self.failures
                .retain(|(source, _)| source != &completion.key);
            self.failures.push_back((completion.key.clone(), now));
            return None;
        };
        self.failures
            .retain(|(source, _)| source != &completion.key);
        if !keep {
            if matches!(completion.key.source, ArtworkSource::Remote(_)) {
                let _ = std::fs::remove_file(&artwork.path);
            }
            return None;
        }
        self.entries.push_back(CacheEntry {
            key: completion.key.clone(),
            artwork: artwork.clone(),
        });
        while self.entries.len() > CACHE_CAPACITY {
            if let Some(entry) = self.entries.pop_front()
                && matches!(entry.key.source, ArtworkSource::Remote(_))
            {
                let _ = std::fs::remove_file(entry.artwork.path);
            }
        }
        Some(artwork.clone())
    }
}

/// Runs only on the artwork worker: I/O, decoding, resizing, color extraction,
/// encoding, and construction of the reusable pixel handle all happen here.
#[must_use]
pub fn download(request: DownloadRequest) -> DownloadCompletion {
    let result = download_inner(&request);
    if result.is_err() {
        let _ = std::fs::remove_file(&request.path);
    }
    DownloadCompletion {
        key: request.key,
        result,
    }
}

fn download_inner(request: &DownloadRequest) -> Result<PreparedArtwork, String> {
    let bytes = match &request.key.source {
        ArtworkSource::Remote(url) => {
            let agent: Agent = Agent::config_builder()
                .timeout_global(Some(DOWNLOAD_TIMEOUT))
                .build()
                .into();
            let mut response = agent
                .get(url)
                .call()
                .map_err(|error| format!("request failed: {error}"))?;
            response
                .body_mut()
                .with_config()
                .limit(MAX_DOWNLOAD_BYTES)
                .read_to_vec()
                .map_err(|error| format!("unable to read response: {error}"))?
        }
        ArtworkSource::Local(path) => {
            let expected = request.key.local_track.as_ref().map(|track| &track.version);
            if expected.is_some_and(|version| *version != LocalArtworkVersion::read(path)) {
                return Err("local artwork changed before loading".to_owned());
            }
            let file = std::fs::File::open(path)
                .map_err(|error| format!("unable to open artwork: {error}"))?;
            let mut bytes = Vec::new();
            file.take(MAX_DOWNLOAD_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| format!("unable to read artwork: {error}"))?;
            if bytes.len() as u64 > MAX_DOWNLOAD_BYTES {
                return Err("local artwork is too large".to_owned());
            }
            if expected.is_some_and(|version| *version != LocalArtworkVersion::read(path)) {
                return Err("local artwork changed while loading".to_owned());
            }
            bytes
        }
    };
    let format = match image::guess_format(&bytes) {
        Ok(format) => format,
        Err(error) => {
            // Preserve local SVG support; remote images remain raster-only.
            if let ArtworkSource::Local(path) = &request.key.source {
                let handle = icon::from_path(path.clone());
                if matches!(handle.data, icon::Data::Svg(_)) {
                    return Ok(PreparedArtwork {
                        path: path.clone(),
                        handle: icon::from_svg_bytes(bytes).symbolic(handle.symbolic),
                        color: None,
                    });
                }
            }
            return Err(format!("not a recognized image: {error}"));
        }
    };
    if !matches!(
        format,
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP
    ) {
        return Err(format!("unsupported image format: {format:?}"));
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_INPUT_DIMENSION);
    limits.max_image_height = Some(MAX_INPUT_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOCATION);
    reader.limits(limits);
    let image = reader
        .decode()
        .map_err(|error| format!("unable to decode image: {error}"))?;
    let color = dominant_album_color(&image);
    // Avoid upscaling small covers.
    let image = if image.width() > MAX_OUTPUT_DIMENSION || image.height() > MAX_OUTPUT_DIMENSION {
        image.resize(
            MAX_OUTPUT_DIMENSION,
            MAX_OUTPUT_DIMENSION,
            FilterType::Lanczos3,
        )
    } else {
        image
    };
    let path = match &request.key.source {
        ArtworkSource::Remote(_) => {
            image
                .save_with_format(&request.path, ImageFormat::Png)
                .map_err(|error| format!("unable to store image: {error}"))?;
            request.path.clone()
        }
        ArtworkSource::Local(path) => path.clone(),
    };
    let pixels = image.to_rgba8();
    let handle = icon::from_raster_pixels(pixels.width(), pixels.height(), pixels.into_raw());
    Ok(PreparedArtwork {
        path,
        handle,
        color,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn local_key(path: &std::path::Path) -> ArtworkKey {
        ArtworkKey {
            source: ArtworkSource::Local(path.to_owned()),
            local_track: Some(Box::new(crate::model::LocalArtworkKey {
                player: Some("player".into()),
                track_id: None,
                title: "Same title".into(),
                artist: "Same artist".into(),
                version: LocalArtworkVersion::read(path),
            })),
        }
    }

    #[test]
    fn changed_local_files_get_new_cache_entries_and_reject_obsolete_jobs() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cover");
        std::fs::write(&path, png_bytes(2, 2)).unwrap();
        let old = local_key(&path);
        let mut cache = ArtworkCache::new().unwrap();
        let Resolution::Download(request) = cache.resolve(&old) else {
            panic!("expected job")
        };
        assert!(cache.complete(&download(request), true).is_some());
        // Same path/title/artist and no track ID; the file version is sufficient.
        std::fs::write(&path, png_bytes(16, 8)).unwrap();
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        let new = local_key(&path);
        assert_ne!(old, new);
        let Resolution::Download(request) = cache.resolve(&new) else {
            panic!("must not reuse stale pixels")
        };
        assert!(cache.complete(&download(request), true).is_some());
        assert!(matches!(cache.resolve(&new), Resolution::Cached(_)));
        let obsolete = DownloadRequest {
            key: old,
            path: directory.path().join("unused.png"),
        };
        assert!(download(obsolete).result.is_err());
    }

    #[test]
    fn atomic_replacement_with_same_length_and_mtime_changes_file_version() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cover");
        std::fs::write(&path, b"old").unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let old = LocalArtworkVersion::read(&path).unwrap();
        let replacement = directory.path().join("replacement");
        std::fs::write(&replacement, b"new").unwrap();
        std::fs::File::open(&replacement)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        std::fs::rename(replacement, &path).unwrap();
        assert_ne!(LocalArtworkVersion::read(&path).as_ref(), Some(&old));
    }

    #[test]
    fn missing_local_file_can_recover_without_changing_track_identity() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cover");
        let missing = local_key(&path);
        let mut cache = ArtworkCache::new().unwrap();
        let Resolution::Download(request) = cache.resolve(&missing) else {
            panic!("expected job")
        };
        assert!(cache.complete(&download(request), true).is_none());
        std::fs::write(&path, png_bytes(2, 2)).unwrap();
        let recovered = local_key(&path);
        assert_ne!(missing, recovered);
        let Resolution::Download(request) = cache.resolve(&recovered) else {
            panic!("new file version bypasses old failure cooldown")
        };
        assert!(cache.complete(&download(request), true).is_some());
    }

    fn remote(url: &str) -> ArtworkKey {
        ArtworkSource::Remote(url.to_owned()).into()
    }

    fn completion(url: &str, path: PathBuf) -> DownloadCompletion {
        std::fs::write(&path, b"cached").unwrap();
        DownloadCompletion {
            key: remote(url),
            result: Ok(PreparedArtwork {
                path,
                handle: icon::from_raster_pixels(1, 1, vec![30, 80, 180, 255]),
                color: Some(Color::from_rgb8(30, 80, 180)),
            }),
        }
    }

    fn serve_with_headers(status: &str, headers: String, body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let status = status.to_owned();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request);
            write!(
                stream,
                "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body).unwrap();
        });
        format!("http://{address}/cover")
    }

    fn serve_once(status: &str, body: Vec<u8>) -> String {
        serve_with_headers(status, String::new(), body)
    }

    fn png_bytes(width: u32, height: u32) -> Vec<u8> {
        let image = RgbaImage::from_pixel(width, height, Rgba([30, 80, 180, 255]));
        let mut bytes = Cursor::new(Vec::new());
        image
            .write_to(&mut bytes, ImageFormat::Png)
            .expect("encode test image");
        bytes.into_inner()
    }

    #[test]
    fn deduplicates_requests_and_reuses_cached_files() {
        let mut cache = ArtworkCache::new().unwrap();
        let Resolution::Download(request) = cache.resolve(&remote("https://example.com/a")) else {
            panic!("first lookup should download");
        };
        assert!(matches!(
            cache.resolve(&remote("https://example.com/a")),
            Resolution::Pending
        ));

        let completion = completion("https://example.com/a", request.path.clone());
        let prepared = cache.complete(&completion, true).unwrap();
        assert_eq!(prepared.path, request.path);
        let Resolution::Cached(reused) = cache.resolve(&remote("https://example.com/a")) else {
            panic!("expected cached cover");
        };
        assert_eq!(reused.path, prepared.path);
        assert_eq!(reused.color, prepared.color);
        assert_eq!(
            format!("{:?}", reused.handle),
            format!("{:?}", prepared.handle)
        );
    }

    #[test]
    fn discards_stale_downloads() {
        let mut cache = ArtworkCache::new().unwrap();
        let Resolution::Download(request) = cache.resolve(&remote("https://example.com/a")) else {
            panic!("lookup should download");
        };
        let completion = completion("https://example.com/a", request.path.clone());

        assert!(cache.complete(&completion, false).is_none());
        assert!(!request.path.exists());
        assert!(matches!(
            cache.resolve(&remote("https://example.com/a")),
            Resolution::Download(_)
        ));
    }

    #[test]
    fn evicts_least_recently_used_entry() {
        let mut cache = ArtworkCache::new().unwrap();
        let mut first_path = None;
        for index in 0..=CACHE_CAPACITY {
            let url = format!("https://example.com/{index}");
            let Resolution::Download(request) = cache.resolve(&remote(&url)) else {
                panic!("unique URL should download");
            };
            if index == 0 {
                first_path = Some(request.path.clone());
            }
            cache.complete(&completion(&url, request.path), true);
        }

        let first_path = first_path.unwrap();
        assert!(!first_path.exists());
        assert_eq!(cache.entries.len(), CACHE_CAPACITY);
    }

    #[test]
    fn downloads_and_normalizes_supported_images() {
        let directory = tempfile::tempdir().unwrap();
        let request = DownloadRequest {
            key: remote(&serve_once("200 OK", png_bytes(1200, 600))),
            path: directory.path().join("cover.png"),
        };

        let completion = download(request);
        let path = completion.result.unwrap().path;
        let image = image::open(path).unwrap();
        assert_eq!((image.width(), image.height()), (512, 256));
    }

    #[test]
    fn follows_http_redirects() {
        let directory = tempfile::tempdir().unwrap();
        let destination = serve_once("200 OK", png_bytes(2, 2));
        let redirect = serve_with_headers(
            "302 Found",
            format!("Location: {destination}\r\n"),
            Vec::new(),
        );
        let completion = download(DownloadRequest {
            key: remote(&redirect),
            path: directory.path().join("cover.png"),
        });

        assert!(completion.result.is_ok());
    }

    #[test]
    fn rejects_http_errors_invalid_images_and_excessive_dimensions() {
        let directory = tempfile::tempdir().unwrap();
        for (index, status, body) in [
            (0, "404 Not Found", png_bytes(1, 1)),
            (1, "200 OK", b"not an image".to_vec()),
            (2, "200 OK", png_bytes(MAX_INPUT_DIMENSION + 1, 1)),
        ] {
            let completion = download(DownloadRequest {
                key: remote(&serve_once(status, body)),
                path: directory.path().join(format!("cover-{index}.png")),
            });
            assert!(completion.result.is_err());
            assert!(!directory.path().join(format!("cover-{index}.png")).exists());
        }
    }

    #[test]
    fn rejects_oversized_responses() {
        let directory = tempfile::tempdir().unwrap();
        let oversized_length = usize::try_from(MAX_DOWNLOAD_BYTES).unwrap() + 1;
        let completion = download(DownloadRequest {
            key: remote(&serve_once("200 OK", vec![0; oversized_length])),
            path: directory.path().join("cover.png"),
        });

        assert!(completion.result.is_err());
    }
    #[test]
    fn failed_download_cooldown_expires_and_success_is_cached() {
        let mut cache = ArtworkCache::new().unwrap();
        let source = remote("https://example.com/a");
        let now = Instant::now();
        let Resolution::Download(_) = cache.resolve_at(&source, now) else {
            panic!("expected request");
        };
        let failure = DownloadCompletion {
            key: source.clone(),
            result: Err("network unavailable".into()),
        };
        cache.complete_at(&failure, true, now);
        assert!(cache.retry_pending(&source));
        assert!(matches!(
            cache.resolve_at(
                &source,
                now + (RETRY_COOLDOWN
                    .checked_sub(Duration::from_millis(1))
                    .unwrap())
            ),
            Resolution::Pending
        ));
        let Resolution::Download(request) = cache.resolve_at(&source, now + RETRY_COOLDOWN) else {
            panic!("cooldown must allow retry");
        };
        let success = completion("https://example.com/a", request.path);
        assert!(
            cache
                .complete_at(&success, true, now + RETRY_COOLDOWN)
                .is_some()
        );
        assert!(matches!(
            cache.resolve_at(&source, now + RETRY_COOLDOWN),
            Resolution::Cached(_)
        ));
        assert!(cache.failures.is_empty());
        assert!(!cache.retry_pending(&source));
    }

    #[test]
    fn rapid_changes_run_one_job_then_resolve_only_the_latest_source() {
        let mut cache = ArtworkCache::new().unwrap();
        let Resolution::Download(first) = cache.resolve(&remote("https://example.com/0")) else {
            panic!("expected first job");
        };
        for index in 1..100 {
            assert!(matches!(
                cache.resolve(&remote(&format!("https://example.com/{index}"))),
                Resolution::Pending
            ));
        }
        let stale = completion("https://example.com/0", first.path.clone());
        assert!(cache.complete(&stale, false).is_none());
        assert!(!first.path.exists());
        let latest = remote("https://example.com/99");
        let Resolution::Download(request) = cache.resolve(&latest) else {
            panic!("latest source should proceed");
        };
        assert_eq!(request.key, latest);
        // Even a late duplicate completion must not release the active slot.
        assert!(cache.complete(&stale, false).is_none());
        assert_eq!(cache.in_flight.as_ref(), Some(&latest));
        cache.complete(
            &DownloadCompletion {
                key: latest,
                result: Err("failed".into()),
            },
            false,
        );
        assert!(matches!(
            cache.resolve(&remote("https://example.com/100")),
            Resolution::Download(_)
        ));
    }

    #[test]
    fn extensionless_local_artwork_is_decoded_by_content_and_cached() {
        let directory = tempfile::tempdir().unwrap();
        let source_path = directory.path().join("cover");
        std::fs::write(&source_path, png_bytes(16, 8)).unwrap();
        let source: ArtworkKey = ArtworkSource::Local(source_path.clone()).into();
        let mut cache = ArtworkCache::new().unwrap();
        let Resolution::Download(request) = cache.resolve(&source) else {
            panic!("expected local job");
        };
        let completion = download(request);
        let artwork = cache.complete(&completion, true).unwrap();
        assert!(artwork.color.is_some());
        assert!(matches!(artwork.handle.data, icon::Data::Image(_)));
        assert_eq!(
            ImageReader::open(&artwork.path)
                .unwrap()
                .with_guessed_format()
                .unwrap()
                .into_dimensions()
                .unwrap(),
            (16, 8)
        );
        assert_eq!(
            std::fs::read_dir(cache.directory.path()).unwrap().count(),
            0
        );
        // Reuse does not reopen the source or decode it again.
        std::fs::remove_file(source_path).unwrap();
        assert!(matches!(cache.resolve(&source), Resolution::Cached(_)));
    }

    #[test]
    fn local_svg_is_preserved_but_remote_svg_is_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let bytes = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="red"/></svg>"#;
        let source_path = directory.path().join("cover.svg");
        std::fs::write(&source_path, bytes).unwrap();
        let local = download(DownloadRequest {
            key: ArtworkSource::Local(source_path).into(),
            path: directory.path().join("local.png"),
        })
        .result
        .unwrap();
        assert!(matches!(local.handle.data, icon::Data::Svg(_)));
        assert!(local.color.is_none());
        assert!(
            download(DownloadRequest {
                key: remote(&serve_once("200 OK", bytes.to_vec())),
                path: directory.path().join("remote.png")
            })
            .result
            .is_err()
        );
    }

    #[test]
    fn invalid_local_artwork_releases_slot_and_can_recover() {
        let directory = tempfile::tempdir().unwrap();
        let source_path = directory.path().join("cover");
        std::fs::write(&source_path, b"invalid").unwrap();
        let source: ArtworkKey = ArtworkSource::Local(source_path.clone()).into();
        let mut cache = ArtworkCache::new().unwrap();
        let now = Instant::now();
        let Resolution::Download(request) = cache.resolve_at(&source, now) else {
            panic!("expected job");
        };
        let failure = download(request);
        assert!(failure.result.is_err());
        cache.complete_at(&failure, true, now);
        std::fs::write(&source_path, png_bytes(2, 2)).unwrap();
        let Resolution::Download(request) = cache.resolve_at(&source, now + RETRY_COOLDOWN) else {
            panic!("expected retry");
        };
        assert!(download(request).result.is_ok());
    }
    #[test]
    fn stale_local_results_and_eviction_never_delete_source_files() {
        let directory = tempfile::tempdir().unwrap();
        let source_path = directory.path().join("cover");
        std::fs::write(&source_path, png_bytes(2, 2)).unwrap();
        let source: ArtworkKey = ArtworkSource::Local(source_path.clone()).into();
        let mut cache = ArtworkCache::new().unwrap();
        let Resolution::Download(request) = cache.resolve(&source) else {
            panic!("expected local job");
        };
        assert!(cache.complete(&download(request), false).is_none());
        assert!(source_path.exists());
        let Resolution::Download(request) = cache.resolve(&source) else {
            panic!("expected local retry");
        };
        assert!(cache.complete(&download(request), true).is_some());
        for index in 0..CACHE_CAPACITY {
            let url = format!("https://example.com/{index}");
            let Resolution::Download(request) = cache.resolve(&remote(&url)) else {
                panic!("expected remote job");
            };
            cache.complete(&completion(&url, request.path), true);
        }
        assert!(source_path.exists());
        assert!(!cache.entries.iter().any(|entry| entry.key == source));
    }
    #[test]
    fn rapid_failures_do_not_evict_an_unexpired_cooldown() {
        let mut cache = ArtworkCache::new().unwrap();
        let now = Instant::now();
        for index in 0..=CACHE_CAPACITY {
            let source = remote(&format!("https://example.com/{index}"));
            assert!(matches!(
                cache.resolve_at(&source, now),
                Resolution::Download(_)
            ));
            cache.complete_at(
                &DownloadCompletion {
                    key: source,
                    result: Err("offline".into()),
                },
                false,
                now,
            );
        }
        let first = remote("https://example.com/0");
        assert!(matches!(cache.resolve_at(&first, now), Resolution::Pending));
        assert!(matches!(
            cache.resolve_at(&first, now + RETRY_COOLDOWN),
            Resolution::Download(_)
        ));
        assert!(cache.failures.is_empty());
    }
}
