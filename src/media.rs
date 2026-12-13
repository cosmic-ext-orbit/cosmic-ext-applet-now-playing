use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc as std_mpsc};
use std::thread;
use std::time::Duration;

use cosmic::iced::futures::channel::mpsc;
use cosmic::iced::futures::{SinkExt, executor::block_on};
use cosmic::iced::{Subscription, stream::channel};
use dbus::arg::PropMap;
use dbus::blocking::Connection;
use dbus::blocking::stdintf::org_freedesktop_dbus::PropertiesPropertiesChanged;
use dbus::message::MatchRule;
use mpris::{PlaybackStatus, PlayerFinder, TrackID};
use url::Url;

use crate::artwork::LocalArtworkVersion;
use crate::fl;
use crate::model::{ArtworkSource, MediaSnapshot, NowPlayingData, PlaybackState, PlayerInfo};

const SEEK_INTERVAL: Duration = Duration::from_secs(10);
const LISTENER_WAKE_INTERVAL: Duration = Duration::from_secs(1);
const RECONNECT_INTERVAL: Duration = Duration::from_secs(1);
const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const MPRIS_PLAYER_INTERFACE: &str = "org.mpris.MediaPlayer2.Player";
const MPRIS_PLAYER_PREFIX: &str = "org.mpris.MediaPlayer2.";
const METADATA_PROPERTY: &str = "Metadata";
const PLAYBACK_STATUS_PROPERTY: &str = "PlaybackStatus";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MediaCommand {
    Previous,
    SeekBackward,
    SeekForward,
    TogglePlayPause,
    Next,
}

pub fn subscription() -> Subscription<MediaSnapshot> {
    Subscription::run(monitor)
}

type CommandRequest = (String, MediaCommand);

static COMMAND_QUEUE: OnceLock<std_mpsc::Sender<CommandRequest>> = OnceLock::new();

/// Queues a command for the selected player without blocking the caller.
///
/// Commands run in order on a dedicated thread, because slow players can take
/// a while to answer over D-Bus.
pub fn enqueue_command(selected_player: Option<&str>, command: MediaCommand) {
    let Some(selected_player) = selected_player else {
        eprintln!("no media player is selected");
        return;
    };

    let queue = COMMAND_QUEUE.get_or_init(spawn_command_worker);
    if queue.send((selected_player.to_owned(), command)).is_err() {
        eprintln!("unable to run MPRIS command {command:?}: command worker is not running");
    }
}

fn spawn_command_worker() -> std_mpsc::Sender<CommandRequest> {
    let (sender, receiver) = std_mpsc::channel();
    if let Err(error) = thread::Builder::new()
        .name("media-commands".to_owned())
        .spawn(move || command_loop(&receiver, run_command))
    {
        eprintln!("unable to start MPRIS command worker: {error}");
    }
    sender
}

fn command_loop(
    receiver: &std_mpsc::Receiver<CommandRequest>,
    mut execute: impl FnMut(&str, MediaCommand) -> Result<(), String>,
) {
    for (selected_player, command) in receiver {
        if let Err(error) = execute(&selected_player, command) {
            eprintln!("{error}");
        }
    }
}

// A fresh connection per command: reusing one PlayerFinder made back-to-back
// commands to slow players time out.
fn run_command(selected_player: &str, command: MediaCommand) -> Result<(), String> {
    let finder =
        PlayerFinder::new().map_err(|error| format!("unable to connect to MPRIS: {error}"))?;
    dispatch_command(&finder, selected_player, command)
}

fn dispatch_command(
    finder: &PlayerFinder,
    selected_player: &str,
    command: MediaCommand,
) -> Result<(), String> {
    let players = finder
        .find_all()
        .map_err(|error| format!("unable to list MPRIS players: {error}"))?;
    let player = players
        .iter()
        .find(|player| player.bus_name() == selected_player)
        .ok_or_else(|| format!("selected MPRIS player disappeared: {selected_player}"))?;

    let result = match command {
        MediaCommand::Previous => player.previous(),
        MediaCommand::TogglePlayPause => player.play_pause(),
        MediaCommand::Next => player.next(),
        MediaCommand::SeekBackward | MediaCommand::SeekForward => {
            player.can_control().and_then(|can_control| {
                if can_control {
                    player.checked_seek(seek_offset(command)).map(|_| ())
                } else {
                    Ok(())
                }
            })
        }
    };

    result.map_err(|error| {
        format!(
            "MPRIS command {command:?} failed for {}: {error}",
            player.identity()
        )
    })
}

fn seek_offset(command: MediaCommand) -> i64 {
    // MPRIS Seek takes a signed offset in microseconds, not seconds.
    let microseconds = i64::try_from(SEEK_INTERVAL.as_micros())
        .expect("fixed seek interval fits MPRIS microseconds");
    match command {
        MediaCommand::SeekBackward => -microseconds,
        MediaCommand::SeekForward => microseconds,
        _ => unreachable!("seek offsets apply only to seek commands"),
    }
}

fn monitor() -> impl cosmic::iced::futures::Stream<Item = MediaSnapshot> {
    channel(8, |mut output: mpsc::Sender<MediaSnapshot>| async move {
        thread::spawn(move || monitor_loop(&mut output));
    })
}

fn monitor_loop(output: &mut mpsc::Sender<MediaSnapshot>) {
    let mut last_sent = None;

    loop {
        if output.is_closed() {
            break;
        }

        let event_monitor = match EventMonitor::new() {
            Ok(event_monitor) => event_monitor,
            Err(error) => {
                eprintln!("unable to listen for MPRIS events: {error}");
                thread::sleep(RECONNECT_INTERVAL);
                continue;
            }
        };

        let finder = match PlayerFinder::new() {
            Ok(finder) => finder,
            Err(error) => {
                eprintln!("unable to connect to MPRIS: {error}");
                thread::sleep(RECONNECT_INTERVAL);
                continue;
            }
        };

        let snapshot = match scan(&finder) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                eprintln!("unable to read MPRIS players: {error}");
                thread::sleep(RECONNECT_INTERVAL);
                continue;
            }
        };

        if !send_snapshot_if_changed(output, &mut last_sent, snapshot) {
            break;
        }

        let mut last_file_check = std::time::Instant::now();
        loop {
            if output.is_closed() {
                return;
            }

            let refresh = match event_monitor.process_next_batch() {
                Ok(refresh) => refresh,
                Err(error) => {
                    eprintln!("unable to process MPRIS events: {error}");
                    break;
                }
            };

            if !refresh {
                if last_file_check.elapsed() >= LISTENER_WAKE_INTERVAL {
                    last_file_check = std::time::Instant::now();
                    if let Some(mut snapshot) = last_sent.clone() {
                        snapshot.playback_changes.clear();
                        refresh_local_artwork_versions(&mut snapshot);
                        if !send_snapshot_if_changed(output, &mut last_sent, snapshot) {
                            return;
                        }
                    }
                }
                continue;
            }

            let snapshot = match scan_with_changes(&finder, event_monitor.take_playback_changes()) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    eprintln!("unable to refresh MPRIS players after an event: {error}");
                    break;
                }
            };

            if !send_snapshot_if_changed(output, &mut last_sent, snapshot) {
                return;
            }
        }

        thread::sleep(RECONNECT_INTERVAL);
    }
}

struct EventMonitor {
    connection: Connection,
    refresh_requested: Arc<AtomicBool>,
    playback_changes: Arc<Mutex<Vec<(String, PlaybackState)>>>,
}

impl EventMonitor {
    fn new() -> Result<Self, dbus::Error> {
        let connection = Connection::new_session()?;
        let refresh_requested = Arc::new(AtomicBool::new(false));

        let playback_changes = Arc::new(Mutex::new(Vec::new()));
        let properties_changes = Arc::clone(&playback_changes);
        let properties_flag = Arc::clone(&refresh_requested);
        let properties_rule =
            MatchRule::new_signal("org.freedesktop.DBus.Properties", "PropertiesChanged")
                .with_path(MPRIS_PATH);
        connection.add_match(
            properties_rule,
            move |change: PropertiesPropertiesChanged, _, message| {
                if is_relevant_properties_change(
                    &change.interface_name,
                    &change.changed_properties,
                    &change.invalidated_properties,
                ) {
                    if let Some(state) = change
                        .changed_properties
                        .get(PLAYBACK_STATUS_PROPERTY)
                        .and_then(|value| value.0.as_str())
                        .and_then(status_from_signal)
                        && let Some(sender) = message.sender()
                    {
                        properties_changes
                            .lock()
                            .unwrap()
                            .push((sender.to_string(), state));
                    }
                    properties_flag.store(true, Ordering::Release);
                }
                true
            },
        )?;

        let owner_flag = Arc::clone(&refresh_requested);
        let owner_changes = Arc::clone(&playback_changes);
        let owner_rule = MatchRule::new_signal("org.freedesktop.DBus", "NameOwnerChanged")
            .with_sender("org.freedesktop.DBus")
            .with_path("/org/freedesktop/DBus");
        connection.add_match(
            owner_rule,
            move |(name, old_owner, new_owner): (String, String, String), _, _| {
                if is_mpris_owner_change(&name, &old_owner, &new_owner) {
                    if !old_owner.is_empty() {
                        // A name can be reused before the next scan. Forget the
                        // old owner's status so a replacement can start playback.
                        owner_changes
                            .lock()
                            .unwrap()
                            .push((name, PlaybackState::Unknown));
                    }
                    owner_flag.store(true, Ordering::Release);
                }
                true
            },
        )?;

        Ok(Self {
            connection,
            refresh_requested,
            playback_changes,
        })
    }

    fn take_playback_changes(&self) -> Vec<(String, PlaybackState)> {
        std::mem::take(&mut *self.playback_changes.lock().unwrap())
    }

    fn process_next_batch(&self) -> Result<bool, dbus::Error> {
        self.connection.process(LISTENER_WAKE_INTERVAL)?;

        if !self.refresh_requested.load(Ordering::Acquire) {
            return Ok(false);
        }

        while self.connection.process(Duration::ZERO)? {}

        Ok(self.refresh_requested.swap(false, Ordering::AcqRel))
    }
}

fn is_relevant_properties_change(
    interface_name: &str,
    changed_properties: &PropMap,
    invalidated_properties: &[String],
) -> bool {
    interface_name == MPRIS_PLAYER_INTERFACE
        && [METADATA_PROPERTY, PLAYBACK_STATUS_PROPERTY]
            .iter()
            .any(|property| {
                changed_properties.contains_key(*property)
                    || invalidated_properties
                        .iter()
                        .any(|invalidated| invalidated == property)
            })
}

fn is_mpris_owner_change(name: &str, old_owner: &str, new_owner: &str) -> bool {
    name.starts_with(MPRIS_PLAYER_PREFIX) && old_owner != new_owner
}

fn send_snapshot_if_changed(
    output: &mut mpsc::Sender<MediaSnapshot>,
    last_sent: &mut Option<MediaSnapshot>,
    snapshot: MediaSnapshot,
) -> bool {
    if !snapshot_has_changed(last_sent.as_ref(), &snapshot) {
        return true;
    }

    if block_on(output.send(snapshot.clone())).is_err() {
        return false;
    }

    *last_sent = Some(snapshot);
    true
}

fn snapshot_has_changed(last_sent: Option<&MediaSnapshot>, snapshot: &MediaSnapshot) -> bool {
    !snapshot.playback_changes.is_empty()
        || last_sent.map(|previous| &previous.players) != Some(&snapshot.players)
}

fn scan(finder: &PlayerFinder) -> Result<MediaSnapshot, mpris::FindingError> {
    scan_with_changes(finder, Vec::new())
}

fn scan_with_changes(
    finder: &PlayerFinder,
    changes: Vec<(String, PlaybackState)>,
) -> Result<MediaSnapshot, mpris::FindingError> {
    let players = finder.find_all()?;
    let playback_changes = changes
        .into_iter()
        .flat_map(|(sender, state)| {
            players
                .iter()
                .filter(move |player| player.unique_name() == sender || player.bus_name() == sender)
                .map(move |player| (player.bus_name().to_owned(), state))
        })
        .collect();
    let mut snapshot = MediaSnapshot {
        players: players.iter().map(player_info).collect(),
        playback_changes,
    };
    refresh_local_artwork_versions(&mut snapshot);
    Ok(snapshot)
}

// Called only by the monitor thread, including its idle wakeups. No D-Bus
// polling or decoding is needed to detect a player overwriting a cover in place.
fn refresh_local_artwork_versions(snapshot: &mut MediaSnapshot) {
    for player in &mut snapshot.players {
        let track = &mut player.now_playing;
        track.local_artwork_version = match &track.artwork_source {
            Some(ArtworkSource::Local(path)) => LocalArtworkVersion::read(path),
            _ => None,
        };
    }
}

fn status_from_signal(value: &str) -> Option<PlaybackState> {
    match value {
        "Playing" => Some(PlaybackState::Playing),
        "Paused" => Some(PlaybackState::Paused),
        "Stopped" => Some(PlaybackState::Stopped),
        _ => None,
    }
}

fn player_info(player: &mpris::Player) -> PlayerInfo {
    PlayerInfo {
        id: player.bus_name().to_owned(),
        identity: player.identity().to_owned(),
        now_playing: now_playing(player),
    }
}

fn now_playing(player: &mpris::Player) -> NowPlayingData {
    let state = playback_state(player);
    let Ok(metadata) = player.get_metadata() else {
        return NowPlayingData {
            state,
            ..NowPlayingData::nothing_playing()
        };
    };

    metadata_now_playing(&metadata, state)
}

fn metadata_now_playing(metadata: &mpris::Metadata, state: PlaybackState) -> NowPlayingData {
    let track_id = metadata.track_id();
    if metadata.is_empty() || track_id == Some(TrackID::no_track()) {
        return NowPlayingData {
            state,
            ..NowPlayingData::nothing_playing()
        };
    }

    let title = metadata
        .title()
        .map_or_else(|| fl!("unknown-title"), ToOwned::to_owned);
    let artist = metadata
        .artists()
        .and_then(|artists| artists.first().copied())
        .map_or_else(|| fl!("unknown-artist"), ToOwned::to_owned);

    NowPlayingData {
        text: format!("{title} - {artist}"),
        title,
        artist,
        state,
        artwork_source: metadata.art_url().and_then(artwork_source),
        track_id: track_id.map(String::from),
        local_artwork_version: None,
        has_usable_metadata: true,
    }
}

fn playback_state(player: &mpris::Player) -> PlaybackState {
    match player.get_playback_status() {
        Ok(PlaybackStatus::Playing) => PlaybackState::Playing,
        Ok(PlaybackStatus::Paused) => PlaybackState::Paused,
        Ok(PlaybackStatus::Stopped) => PlaybackState::Stopped,
        Err(_) => PlaybackState::Unknown,
    }
}

fn artwork_source(value: &str) -> Option<ArtworkSource> {
    if !has_valid_percent_encoding(value) {
        return None;
    }

    let url = Url::parse(value).ok()?;
    match url.scheme() {
        "file" => url.to_file_path().ok().map(ArtworkSource::Local),
        "http" | "https" => Some(ArtworkSource::Remote(url.into())),
        _ => None,
    }
}

fn has_valid_percent_encoding(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len()
                || !bytes[index + 1].is_ascii_hexdigit()
                || !bytes[index + 2].is_ascii_hexdigit()
            {
                return false;
            }
            index += 3;
        } else {
            index += 1;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{
        MPRIS_PLAYER_INTERFACE, artwork_source, is_mpris_owner_change,
        is_relevant_properties_change, snapshot_has_changed, status_from_signal,
    };
    use crate::model::{ArtworkSource, MediaSnapshot, PlaybackState};
    use dbus::arg::{PropMap, Variant};
    use std::path::PathBuf;

    #[test]
    fn track_identity_handles_missing_invalid_and_no_track_metadata() {
        use mpris::{Metadata, MetadataValue};
        for (id, expected) in [
            (Some("/track/one"), Some("/track/one")),
            (Some("invalid track"), None),
            (None, None),
        ] {
            let mut fields = std::collections::HashMap::from([(
                "xesam:title".to_owned(),
                MetadataValue::String("Same title".into()),
            )]);
            if let Some(id) = id {
                fields.insert("mpris:trackid".into(), MetadataValue::String(id.into()));
            }
            let data = super::metadata_now_playing(&Metadata::from(fields), PlaybackState::Playing);
            assert!(data.has_usable_metadata);
            assert_eq!(data.track_id.as_deref(), expected);
        }
        let no_track = super::metadata_now_playing(
            &Metadata::new(mpris::TrackID::no_track().to_string()),
            PlaybackState::Playing,
        );
        assert!(!no_track.has_usable_metadata);
        assert!(no_track.track_id.is_none());
        assert!(
            !super::metadata_now_playing(&Metadata::default(), PlaybackState::Playing)
                .has_usable_metadata
        );
    }

    #[test]
    fn background_file_refresh_invalidates_local_artwork_without_playback_events() {
        use crate::artwork::PreparedArtwork;
        use crate::model::{AppModel, NowPlayingData, PlayerInfo};
        use crate::settings::AppSettings;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cover");
        std::fs::write(&path, b"old").unwrap();
        let mut snapshot = MediaSnapshot {
            players: vec![PlayerInfo {
                id: "a".into(),
                identity: "Player".into(),
                now_playing: NowPlayingData {
                    has_usable_metadata: true,
                    artwork_source: Some(ArtworkSource::Local(path.clone())),
                    ..NowPlayingData::nothing_playing()
                },
            }],
            ..MediaSnapshot::default()
        };
        super::refresh_local_artwork_versions(&mut snapshot);
        let mut model = AppModel::new(AppSettings::default(), snapshot.clone());
        let old_key = model.artwork_key().unwrap();
        let prepared = PreparedArtwork {
            path: path.clone(),
            handle: cosmic::widget::icon::from_raster_pixels(1, 1, vec![0, 0, 0, 255]),
            color: None,
        };
        assert!(model.apply_artwork(&old_key, prepared.clone()));
        let unchanged = snapshot.clone();
        super::refresh_local_artwork_versions(&mut snapshot);
        assert!(!snapshot_has_changed(Some(&unchanged), &snapshot));
        std::fs::write(&path, b"new longer content").unwrap();
        super::refresh_local_artwork_versions(&mut snapshot);
        assert!(snapshot_has_changed(Some(&unchanged), &snapshot));
        assert!(snapshot.playback_changes.is_empty());
        model.apply_snapshot(snapshot.clone());
        assert!(model.artwork.is_none());
        assert!(!model.apply_artwork(&old_key, prepared));
        std::fs::remove_file(&path).unwrap();
        super::refresh_local_artwork_versions(&mut snapshot);
        assert!(
            snapshot.players[0]
                .now_playing
                .local_artwork_version
                .is_none()
        );
    }

    fn changed_properties(names: &[&str]) -> PropMap {
        names
            .iter()
            .map(|name| {
                (
                    (*name).to_owned(),
                    Variant(Box::new(String::new()) as Box<dyn dbus::arg::RefArg>),
                )
            })
            .collect()
    }

    #[test]
    fn refreshes_for_displayed_player_properties() {
        for property in ["Metadata", "PlaybackStatus"] {
            assert!(is_relevant_properties_change(
                MPRIS_PLAYER_INTERFACE,
                &changed_properties(&[property]),
                &[],
            ));
            assert!(is_relevant_properties_change(
                MPRIS_PLAYER_INTERFACE,
                &PropMap::new(),
                &[property.to_owned()],
            ));
        }
    }

    #[test]
    fn ignores_unrelated_property_changes() {
        assert!(!is_relevant_properties_change(
            MPRIS_PLAYER_INTERFACE,
            &changed_properties(&["Volume", "Shuffle", "Position"]),
            &[],
        ));
        assert!(!is_relevant_properties_change(
            "org.mpris.MediaPlayer2",
            &changed_properties(&["Metadata"]),
            &[],
        ));
    }

    #[test]
    fn refreshes_only_for_mpris_player_owner_changes() {
        assert!(is_mpris_owner_change(
            "org.mpris.MediaPlayer2.spotify",
            "",
            ":1.42",
        ));
        assert!(is_mpris_owner_change(
            "org.mpris.MediaPlayer2.spotify",
            ":1.42",
            "",
        ));
        assert!(is_mpris_owner_change(
            "org.mpris.MediaPlayer2.spotify",
            ":1.42",
            ":1.43",
        ));
        assert!(!is_mpris_owner_change(
            "org.example.Application",
            "",
            ":1.42",
        ));
        assert!(!is_mpris_owner_change(
            "org.mpris.MediaPlayer2.spotify",
            ":1.42",
            ":1.42",
        ));
    }

    #[test]
    fn suppresses_identical_snapshots() {
        let snapshot = MediaSnapshot::default();

        assert!(snapshot_has_changed(None, &snapshot));
        assert!(!snapshot_has_changed(Some(&snapshot), &snapshot));
    }

    #[test]
    fn identical_final_state_still_delivers_new_playback_events() {
        let snapshot = MediaSnapshot {
            playback_changes: vec![
                ("player".into(), PlaybackState::Paused),
                ("player".into(), PlaybackState::Playing),
            ],
            ..MediaSnapshot::default()
        };
        // Two successive pause/resume batches can have identical contents.
        assert!(snapshot_has_changed(Some(&snapshot), &snapshot));
        assert!(!snapshot_has_changed(
            Some(&snapshot),
            &MediaSnapshot::default()
        ));
    }

    #[test]
    fn parses_only_known_playback_status_signals() {
        assert_eq!(status_from_signal("Playing"), Some(PlaybackState::Playing));
        assert_eq!(status_from_signal("Paused"), Some(PlaybackState::Paused));
        assert_eq!(status_from_signal("Stopped"), Some(PlaybackState::Stopped));
        assert_eq!(status_from_signal("invalid"), None);
    }

    #[test]
    fn parses_local_file_urls() {
        assert_eq!(
            artwork_source("file:///home/user/Music/Album%20Art.png"),
            Some(ArtworkSource::Local(PathBuf::from(
                "/home/user/Music/Album Art.png"
            )))
        );
        assert_eq!(
            artwork_source("file://localhost/home/user/M%C3%BAsica.png"),
            Some(ArtworkSource::Local(PathBuf::from("/home/user/Música.png")))
        );
    }

    #[test]
    fn parses_unescaped_unicode_file_urls() {
        assert_eq!(
            artwork_source("file:///home/user/Música/Portada.png"),
            Some(ArtworkSource::Local(PathBuf::from(
                "/home/user/Música/Portada.png"
            )))
        );
    }

    #[test]
    fn rejects_non_local_and_malformed_file_urls() {
        assert_eq!(
            artwork_source("file://example.com/home/user/cover.png"),
            None
        );
        assert_eq!(artwork_source("file:///home/user/bad%2.png"), None);
        assert_eq!(artwork_source("file:///home/user/bad%ZZ.png"), None);
    }

    #[test]
    fn parses_supported_artwork_sources() {
        assert_eq!(
            artwork_source("file:///home/user/Music/Album%20Art.png"),
            Some(ArtworkSource::Local(PathBuf::from(
                "/home/user/Music/Album Art.png"
            )))
        );
        assert_eq!(
            artwork_source("https://example.com/cover%20art.png"),
            Some(ArtworkSource::Remote(
                "https://example.com/cover%20art.png".to_owned()
            ))
        );
        assert_eq!(
            artwork_source("http://example.com/cover.png"),
            Some(ArtworkSource::Remote(
                "http://example.com/cover.png".to_owned()
            ))
        );
    }

    #[test]
    fn rejects_unsupported_and_malformed_artwork_sources() {
        assert_eq!(artwork_source("ftp://example.com/cover.png"), None);
        assert_eq!(artwork_source("https://example.com/bad%ZZ.png"), None);
        assert_eq!(artwork_source("not a URL"), None);
    }
}

#[cfg(test)]
#[path = "media_tests.rs"]
mod command_tests;
