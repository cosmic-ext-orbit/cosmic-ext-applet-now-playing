use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use cosmic::iced::Color;

use crate::artwork::{LocalArtworkVersion, PreparedArtwork};
use crate::fl;
use crate::settings::AppSettings;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ArtworkSource {
    Local(PathBuf),
    Remote(String),
}

/// Remote URLs identify reusable covers; local paths may be overwritten by
/// players, so include track/player identity and a background-sampled file version.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArtworkKey {
    pub source: ArtworkSource,
    pub local_track: Option<Box<LocalArtworkKey>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalArtworkKey {
    pub player: Option<String>,
    pub track_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub version: Option<LocalArtworkVersion>,
}

impl From<ArtworkSource> for ArtworkKey {
    fn from(source: ArtworkSource) -> Self {
        Self {
            source,
            local_track: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PlaybackState {
    Playing,
    Paused,
    Stopped,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NowPlayingData {
    pub text: String,
    pub title: String,
    pub artist: String,
    pub state: PlaybackState,
    pub artwork_source: Option<ArtworkSource>,
    pub track_id: Option<String>,
    pub local_artwork_version: Option<LocalArtworkVersion>,
    pub has_usable_metadata: bool,
}

impl NowPlayingData {
    #[must_use]
    pub fn nothing_playing() -> Self {
        Self {
            text: fl!("nothing-playing"),
            title: fl!("nothing-playing"),
            artist: String::new(),
            state: PlaybackState::Stopped,
            artwork_source: None,
            track_id: None,
            local_artwork_version: None,
            has_usable_metadata: false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlayerInfo {
    pub id: String,
    pub identity: String,
    pub now_playing: NowPlayingData,
}

impl PlayerInfo {
    #[must_use]
    pub fn track(&self) -> &str {
        if self.now_playing.has_usable_metadata {
            &self.now_playing.text
        } else {
            ""
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MediaSnapshot {
    pub players: Vec<PlayerInfo>,
    /// Playback status signals in arrival order, including transitions hidden by a scan.
    pub playback_changes: Vec<(String, PlaybackState)>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PopupPage {
    #[default]
    Main,
    PlayerList,
    Settings,
}

#[derive(Debug)]
pub struct AppModel {
    pub now_playing: NowPlayingData,
    pub players: Vec<PlayerInfo>,
    pub selected_player: Option<String>,
    pub popup_page: PopupPage,
    pub settings: AppSettings,
    pub album_color: Option<Color>,
    pub artwork: Option<PreparedArtwork>,
    playback_starts: HashMap<String, u64>,
    pending_starts: HashSet<String>,
    playback_sequence: u64,
    initialized: bool,
}

impl AppModel {
    #[must_use]
    pub fn new(settings: AppSettings, snapshot: MediaSnapshot) -> Self {
        let mut model = Self {
            now_playing: NowPlayingData::nothing_playing(),
            players: Vec::new(),
            selected_player: None,
            popup_page: PopupPage::Main,
            settings,
            album_color: None,
            artwork: None,
            playback_starts: HashMap::new(),
            pending_starts: HashSet::new(),
            playback_sequence: 0,
            initialized: false,
        };
        model.apply_snapshot(snapshot);
        model
    }

    pub fn apply_snapshot(&mut self, snapshot: MediaSnapshot) {
        let previous_key = self.artwork_key();
        let mut states: HashMap<_, _> = self
            .players
            .iter()
            .map(|player| (player.id.clone(), player.now_playing.state))
            .collect();
        let mut started = Vec::new();
        if self.initialized || !snapshot.playback_changes.is_empty() {
            // Signals preserve pause/resume and cross-player ordering even when the
            // final scan contains the same statuses as the previous snapshot.
            for (id, state) in &snapshot.playback_changes {
                if states.insert(id.clone(), *state) != Some(*state)
                    && *state == PlaybackState::Playing
                {
                    started.push(id.clone());
                }
            }
            // Also cover new players and invalidated PlaybackStatus properties.
            // A scan cannot establish chronology; use IDs for a stable tie break.
            let mut players: Vec<_> = snapshot.players.iter().collect();
            players.sort_by(|a, b| a.id.cmp(&b.id));
            for player in players {
                if player.now_playing.state == PlaybackState::Playing
                    && states.get(&player.id) != Some(&PlaybackState::Playing)
                {
                    started.push(player.id.clone());
                }
            }
        }
        let mut candidates = HashSet::new();
        for id in started {
            self.playback_sequence += 1;
            self.playback_starts
                .insert(id.clone(), self.playback_sequence);
            candidates.insert(id);
        }
        // PlaybackStatus can arrive before Metadata. Remember the start's original
        // sequence until metadata becomes usable, without inventing another start.
        self.pending_starts.extend(candidates.iter().cloned());
        self.pending_starts.retain(|id| {
            snapshot.players.iter().any(|player| {
                &player.id == id && player.now_playing.state == PlaybackState::Playing
            })
        });
        candidates.extend(self.pending_starts.iter().cloned());
        let automatic_selection = snapshot
            .players
            .iter()
            .filter(|player| {
                candidates.contains(&player.id) && player.now_playing.has_usable_metadata
            })
            .max_by_key(|player| self.playback_starts.get(&player.id).copied().unwrap_or(0))
            .map(|player| player.id.clone());
        self.playback_starts
            .retain(|id, _| snapshot.players.iter().any(|p| &p.id == id));
        let selected = self.selected_player.as_ref().and_then(|selected| {
            snapshot
                .players
                .iter()
                .find(|player| &player.id == selected)
        });

        if self.settings.automatic_player_switching {
            if let Some(id) = automatic_selection {
                let sequence = self.playback_starts[&id];
                self.pending_starts.retain(|id| {
                    self.playback_starts
                        .get(id)
                        .is_some_and(|start| *start > sequence)
                });
                self.selected_player = Some(id);
            } else if !selected.is_some_and(|player| player.now_playing.has_usable_metadata) {
                self.selected_player = snapshot
                    .players
                    .iter()
                    .filter(|p| p.now_playing.has_usable_metadata)
                    .max_by(|a, b| {
                        (
                            a.now_playing.state == PlaybackState::Playing,
                            self.playback_starts.get(&a.id).copied().unwrap_or(0),
                        )
                            .cmp(&(
                                b.now_playing.state == PlaybackState::Playing,
                                self.playback_starts.get(&b.id).copied().unwrap_or(0),
                            ))
                            .then_with(|| b.id.cmp(&a.id))
                    })
                    .map(|player| player.id.clone());
            }
        } else {
            self.pending_starts.clear();
            if selected.is_none() {
                self.selected_player =
                    preferred_player(&snapshot.players).map(|player| player.id.clone());
            }
        }

        self.initialized |= !snapshot.players.is_empty();
        self.players = snapshot.players;
        self.refresh_now_playing(previous_key.as_ref());
    }

    pub fn select_player(&mut self, id: String) {
        if self.players.iter().any(|player| player.id == id) {
            self.pending_starts.clear();
            let previous_key = self.artwork_key();
            self.selected_player = Some(id);
            self.refresh_now_playing(previous_key.as_ref());
        }
    }

    pub fn set_popup_page(&mut self, page: PopupPage) {
        self.popup_page = page;
    }

    pub fn set_album_color_enabled(&mut self, enabled: bool) {
        self.settings.album_color_enabled = enabled;
        self.refresh_album_color();
    }

    pub fn set_previous_control_enabled(&mut self, enabled: bool) {
        self.settings.previous_control_enabled = enabled;
    }

    pub fn set_seek_backward_control_enabled(&mut self, enabled: bool) {
        self.settings.seek_backward_control_enabled = enabled;
    }

    pub fn set_seek_forward_control_enabled(&mut self, enabled: bool) {
        self.settings.seek_forward_control_enabled = enabled;
    }

    pub fn set_play_control_enabled(&mut self, enabled: bool) {
        self.settings.play_control_enabled = enabled;
    }

    pub fn set_next_control_enabled(&mut self, enabled: bool) {
        self.settings.next_control_enabled = enabled;
    }

    #[must_use]
    pub fn artwork_source(&self) -> Option<&ArtworkSource> {
        self.now_playing.artwork_source.as_ref()
    }

    #[must_use]
    pub fn artwork_key(&self) -> Option<ArtworkKey> {
        let source = self.artwork_source()?.clone();
        let local_track = matches!(source, ArtworkSource::Local(_)).then(|| {
            Box::new(LocalArtworkKey {
                player: self.selected_player.clone(),
                track_id: self.now_playing.track_id.clone(),
                title: self.now_playing.title.clone(),
                artist: self.now_playing.artist.clone(),
                version: self.now_playing.local_artwork_version.clone(),
            })
        });
        Some(ArtworkKey {
            source,
            local_track,
        })
    }

    pub fn apply_artwork(&mut self, key: &ArtworkKey, artwork: PreparedArtwork) -> bool {
        if self.artwork_key().as_ref() != Some(key) {
            return false;
        }
        self.artwork = Some(artwork);
        self.refresh_album_color();
        true
    }

    #[must_use]
    pub fn has_active_media(&self) -> bool {
        self.now_playing.has_usable_metadata
    }

    fn refresh_now_playing(&mut self, previous_key: Option<&ArtworkKey>) {
        self.now_playing = self
            .selected_player
            .as_ref()
            .and_then(|selected| self.players.iter().find(|player| &player.id == selected))
            .map_or_else(NowPlayingData::nothing_playing, |player| {
                player.now_playing.clone()
            });
        if self.artwork_key().as_ref() != previous_key {
            self.artwork = None;
        }
        self.refresh_album_color();
    }

    fn refresh_album_color(&mut self) {
        self.album_color = if self.settings.album_color_enabled {
            self.artwork.as_ref().and_then(|artwork| artwork.color)
        } else {
            None
        };
    }
}

fn preferred_player(players: &[PlayerInfo]) -> Option<&PlayerInfo> {
    players
        .iter()
        .find(|player| player.now_playing.state == PlaybackState::Playing)
        .or_else(|| {
            players
                .iter()
                .find(|player| player.now_playing.has_usable_metadata)
        })
        .or_else(|| players.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(id: &str, state: PlaybackState, has_metadata: bool) -> PlayerInfo {
        PlayerInfo {
            id: id.to_owned(),
            identity: id.to_owned(),
            now_playing: NowPlayingData {
                text: id.to_owned(),
                title: id.to_owned(),
                artist: "Artist".to_owned(),
                state,
                artwork_source: None,
                track_id: None,
                local_artwork_version: None,
                has_usable_metadata: has_metadata,
            },
        }
    }

    fn snapshot(players: Vec<PlayerInfo>) -> MediaSnapshot {
        MediaSnapshot {
            players,
            ..MediaSnapshot::default()
        }
    }

    fn automatic_model(players: Vec<PlayerInfo>) -> AppModel {
        AppModel::new(
            AppSettings {
                automatic_player_switching: true,
                ..AppSettings::default()
            },
            snapshot(players),
        )
    }

    #[test]
    fn automatic_initial_selection_is_deterministic_and_requires_metadata() {
        for mut players in [
            vec![
                player("z", PlaybackState::Playing, true),
                player("a", PlaybackState::Playing, true),
                player("empty", PlaybackState::Playing, false),
            ],
            vec![
                player("paused", PlaybackState::Paused, true),
                player("a", PlaybackState::Playing, true),
            ],
        ] {
            let model = automatic_model(players.clone());
            assert_eq!(model.selected_player.as_deref(), Some("a"));
            players.reverse();
            assert_eq!(
                automatic_model(players).selected_player.as_deref(),
                Some("a")
            );
        }
        assert!(
            automatic_model(vec![player("empty", PlaybackState::Playing, false)])
                .selected_player
                .is_none()
        );
        assert_eq!(
            automatic_model(vec![player("paused", PlaybackState::Paused, true)])
                .selected_player
                .as_deref(),
            Some("paused")
        );
        assert!(automatic_model(vec![]).selected_player.is_none());
    }

    #[test]
    fn automatic_selection_follows_starts_and_resumes_among_active_players() {
        let mut one = player("one", PlaybackState::Playing, true);
        let mut two = player("two", PlaybackState::Stopped, true);
        let mut model = automatic_model(vec![one.clone(), two.clone()]);
        two.now_playing.state = PlaybackState::Playing;
        model.apply_snapshot(snapshot(vec![two.clone(), one.clone()]));
        assert_eq!(model.selected_player.as_deref(), Some("two"));
        // Pausing the selected player does not return to a still-playing player.
        two.now_playing.state = PlaybackState::Paused;
        model.apply_snapshot(snapshot(vec![one.clone(), two.clone()]));
        assert_eq!(model.selected_player.as_deref(), Some("two"));
        one.now_playing.state = PlaybackState::Paused;
        model.apply_snapshot(snapshot(vec![one.clone(), two.clone()]));
        one.now_playing.state = PlaybackState::Playing;
        model.apply_snapshot(snapshot(vec![one, two]));
        assert_eq!(model.selected_player.as_deref(), Some("one"));
    }

    #[test]
    fn signal_order_wins_over_player_order_and_captures_batched_resume() {
        let players = vec![
            player("a", PlaybackState::Playing, true),
            player("z", PlaybackState::Playing, true),
        ];
        for order in [["a", "z"], ["z", "a"]] {
            let mut model = automatic_model(players.clone());
            model.apply_snapshot(MediaSnapshot {
                players: players.clone(),
                playback_changes: order
                    .into_iter()
                    .flat_map(|id| {
                        [
                            (id.to_owned(), PlaybackState::Paused),
                            (id.to_owned(), PlaybackState::Playing),
                        ]
                    })
                    .collect(),
            });
            assert_eq!(model.selected_player.as_deref(), Some(order[1]));
        }
    }

    #[test]
    fn manual_selection_survives_metadata_reordering_and_duplicate_playing_signals() {
        let one = player("one", PlaybackState::Playing, true);
        let mut two = player("two", PlaybackState::Playing, true);
        let mut model = automatic_model(vec![one.clone(), two.clone()]);
        model.select_player("two".into());
        two.now_playing.title = "Updated title".into();
        model.apply_snapshot(MediaSnapshot {
            players: vec![two.clone(), one.clone()],
            playback_changes: vec![("one".into(), PlaybackState::Playing)],
        });
        assert_eq!(model.selected_player.as_deref(), Some("two"));
        assert_eq!(model.now_playing.title, "Updated title");
        model.select_player("missing".into());
        assert_eq!(model.selected_player.as_deref(), Some("two"));
        model.apply_snapshot(MediaSnapshot {
            players: vec![one, two],
            playback_changes: vec![
                ("one".into(), PlaybackState::Paused),
                ("one".into(), PlaybackState::Playing),
            ],
        });
        assert_eq!(model.selected_player.as_deref(), Some("one"));
    }

    #[test]
    fn disabled_switching_preserves_manual_selection_across_starts_and_resumes() {
        let one = player("one", PlaybackState::Playing, true);
        let two = player("two", PlaybackState::Paused, true);
        let mut model = AppModel::new(
            AppSettings::default(),
            snapshot(vec![one.clone(), two.clone()]),
        );
        model.select_player("two".into());
        model.apply_snapshot(MediaSnapshot {
            players: vec![one, two],
            playback_changes: vec![
                ("one".into(), PlaybackState::Paused),
                ("one".into(), PlaybackState::Playing),
            ],
        });
        assert_eq!(model.selected_player.as_deref(), Some("two"));
        model.settings.automatic_player_switching = true;
        model.apply_snapshot(snapshot(model.players.clone()));
        assert_eq!(model.selected_player.as_deref(), Some("two"));
    }

    #[test]
    fn delayed_metadata_completes_a_playback_start_only_once() {
        let one = player("one", PlaybackState::Paused, true);
        let mut two = player("two", PlaybackState::Stopped, false);
        let mut model = automatic_model(vec![one.clone(), two.clone()]);
        two.now_playing.state = PlaybackState::Playing;
        model.apply_snapshot(snapshot(vec![one.clone(), two.clone()]));
        assert_eq!(model.selected_player.as_deref(), Some("one"));
        two.now_playing.has_usable_metadata = true;
        model.apply_snapshot(snapshot(vec![one.clone(), two.clone()]));
        assert_eq!(model.selected_player.as_deref(), Some("two"));
        model.select_player("one".into());
        model.apply_snapshot(snapshot(vec![one.clone(), two.clone()]));
        assert_eq!(model.selected_player.as_deref(), Some("one"));
        two.now_playing.state = PlaybackState::Paused;
        model.apply_snapshot(snapshot(vec![one.clone(), two.clone()]));
        two.now_playing.state = PlaybackState::Playing;
        model.apply_snapshot(snapshot(vec![one, two]));
        assert_eq!(model.selected_player.as_deref(), Some("two"));
    }

    #[test]
    fn selected_player_losing_metadata_falls_back_in_either_property_order() {
        for metadata_first in [false, true] {
            let mut selected = player("a", PlaybackState::Playing, true);
            let other = player("b", PlaybackState::Playing, true);
            let mut model = automatic_model(vec![selected.clone(), other.clone()]);
            if metadata_first {
                selected.now_playing.has_usable_metadata = false;
            } else {
                selected.now_playing.state = PlaybackState::Stopped;
            }
            model.apply_snapshot(snapshot(vec![selected.clone(), other.clone()]));
            assert!(model.has_active_media());
            selected.now_playing.has_usable_metadata = false;
            selected.now_playing.state = PlaybackState::Stopped;
            model.apply_snapshot(snapshot(vec![other.clone(), selected.clone()]));
            assert_eq!(model.selected_player.as_deref(), Some("b"));
            assert!(model.has_active_media());
            // An old player's metadata returning alone must not steal selection.
            selected.now_playing.has_usable_metadata = true;
            for _ in 0..3 {
                model.apply_snapshot(snapshot(vec![selected.clone(), other.clone()]));
                assert_eq!(model.selected_player.as_deref(), Some("b"));
            }
        }
    }

    #[test]
    fn empty_selection_has_no_fallback_until_usable_media_arrives() {
        let mut selected = player("a", PlaybackState::Playing, true);
        let mut other = player("b", PlaybackState::Paused, false);
        let mut model = automatic_model(vec![selected.clone(), other.clone()]);
        selected.now_playing.has_usable_metadata = false;
        for _ in 0..3 {
            model.apply_snapshot(snapshot(vec![selected.clone(), other.clone()]));
            assert!(model.selected_player.is_none());
            assert!(!model.has_active_media());
        }
        other.now_playing.has_usable_metadata = true;
        model.apply_snapshot(snapshot(vec![selected, other]));
        assert_eq!(model.selected_player.as_deref(), Some("b"));
    }

    #[test]
    fn fallback_is_deterministic_and_prefers_playing_over_paused_media() {
        for reverse in [false, true] {
            let mut selected = player("a", PlaybackState::Playing, true);
            let mut others = vec![
                player("b", PlaybackState::Paused, true),
                player("c", PlaybackState::Playing, true),
                player("d", PlaybackState::Playing, true),
                player("empty", PlaybackState::Playing, false),
            ];
            if reverse {
                others.reverse();
            }
            let mut initial = others.clone();
            initial.push(selected.clone());
            let mut model = automatic_model(initial);
            selected.now_playing.has_usable_metadata = false;
            others.push(selected);
            model.apply_snapshot(snapshot(others));
            assert_eq!(model.selected_player.as_deref(), Some("c"));
        }
    }

    #[test]
    fn manual_mode_retains_selection_even_when_its_metadata_is_cleared() {
        let mut selected = player("a", PlaybackState::Paused, true);
        let other = player("b", PlaybackState::Playing, true);
        let mut model = AppModel::new(
            AppSettings::default(),
            snapshot(vec![selected.clone(), other.clone()]),
        );
        model.select_player("a".into());
        selected.now_playing.has_usable_metadata = false;
        model.apply_snapshot(snapshot(vec![selected, other]));
        assert_eq!(model.selected_player.as_deref(), Some("a"));
    }

    #[test]
    fn newer_starts_and_manual_selection_supersede_delayed_metadata() {
        for manual in [false, true] {
            let one = player("a", PlaybackState::Paused, true);
            let mut two = player("b", PlaybackState::Stopped, false);
            let mut three = player("c", PlaybackState::Stopped, true);
            let mut model = automatic_model(vec![one.clone(), two.clone(), three.clone()]);
            two.now_playing.state = PlaybackState::Playing;
            model.apply_snapshot(snapshot(vec![one.clone(), two.clone(), three.clone()]));
            if manual {
                model.select_player("c".into());
            } else {
                three.now_playing.state = PlaybackState::Playing;
                model.apply_snapshot(snapshot(vec![one.clone(), two.clone(), three.clone()]));
            }
            two.now_playing.has_usable_metadata = true;
            model.apply_snapshot(snapshot(vec![two, three, one]));
            assert_eq!(model.selected_player.as_deref(), Some("c"));
        }
    }

    #[test]
    fn metadata_before_status_waits_for_playback() {
        let one = player("a", PlaybackState::Paused, true);
        let mut two = player("b", PlaybackState::Stopped, false);
        let mut model = automatic_model(vec![one.clone(), two.clone()]);
        two.now_playing.has_usable_metadata = true;
        model.apply_snapshot(snapshot(vec![one.clone(), two.clone()]));
        assert_eq!(model.selected_player.as_deref(), Some("a"));
        two.now_playing.state = PlaybackState::Playing;
        model.apply_snapshot(snapshot(vec![one, two]));
        assert_eq!(model.selected_player.as_deref(), Some("b"));
    }

    #[test]
    fn idle_startup_preserves_deterministic_selection_and_explicit_event_order() {
        // Explicit events carry chronology even in the first nonempty snapshot.
        let mut model = automatic_model(vec![]);
        model.apply_snapshot(MediaSnapshot {
            players: vec![
                player("a", PlaybackState::Playing, true),
                player("z", PlaybackState::Playing, true),
            ],
            playback_changes: vec![
                ("z".into(), PlaybackState::Playing),
                ("a".into(), PlaybackState::Playing),
            ],
        });
        assert_eq!(model.selected_player.as_deref(), Some("a"));
        let mut model = automatic_model(vec![]);
        model.apply_snapshot(snapshot(vec![]));
        model.apply_snapshot(snapshot(vec![
            player("z", PlaybackState::Playing, true),
            player("a", PlaybackState::Playing, true),
        ]));
        assert_eq!(model.selected_player.as_deref(), Some("a"));
    }

    #[test]
    fn local_track_ids_invalidate_identical_titles_but_remote_urls_remain_reusable() {
        for source in [
            ArtworkSource::Local("/music/cover".into()),
            ArtworkSource::Remote("https://example.com/a".into()),
        ] {
            let mut current = player("a", PlaybackState::Playing, true);
            current.now_playing.artwork_source = Some(source.clone());
            current.now_playing.track_id = Some("/track/one".into());
            let mut model = automatic_model(vec![current.clone()]);
            let old = model.artwork_key().unwrap();
            assert!(model.apply_artwork(&old, artwork()));
            current.now_playing.track_id = Some("/track/two".into());
            model.apply_snapshot(snapshot(vec![current]));
            if matches!(source, ArtworkSource::Local(_)) {
                assert_ne!(model.artwork_key().as_ref(), Some(&old));
                assert!(model.artwork.is_none());
                assert!(!model.apply_artwork(&old, artwork()));
            } else {
                assert_eq!(model.artwork_key().as_ref(), Some(&old));
                assert!(model.artwork.is_some());
            }
        }
    }

    #[test]
    fn disappearance_uses_recent_playback_and_clears_obsolete_history() {
        let one = player("one", PlaybackState::Playing, true);
        let mut two = player("two", PlaybackState::Paused, true);
        let mut three = player("three", PlaybackState::Paused, true);
        let mut model = automatic_model(vec![one.clone(), two.clone(), three.clone()]);
        two.now_playing.state = PlaybackState::Playing;
        model.apply_snapshot(snapshot(vec![one.clone(), two.clone(), three.clone()]));
        three.now_playing.state = PlaybackState::Playing;
        model.apply_snapshot(snapshot(vec![one.clone(), two.clone(), three]));
        model.apply_snapshot(snapshot(vec![one, two.clone()]));
        assert_eq!(model.selected_player.as_deref(), Some("two"));
        assert!(!model.playback_starts.contains_key("three"));
        model.apply_snapshot(snapshot(vec![two]));
        assert_eq!(model.selected_player.as_deref(), Some("two"));
        model.apply_snapshot(snapshot(vec![player(
            "empty",
            PlaybackState::Playing,
            false,
        )]));
        assert!(model.selected_player.is_none());
        assert!(!model.has_active_media());
        model.apply_snapshot(snapshot(vec![]));
        assert!(model.playback_starts.is_empty());
        model.apply_snapshot(snapshot(vec![player(
            "three",
            PlaybackState::Playing,
            true,
        )]));
        assert_eq!(model.selected_player.as_deref(), Some("three"));
    }

    #[test]
    fn replacement_player_can_start_even_if_its_bus_name_and_final_status_match() {
        let players = vec![
            player("one", PlaybackState::Playing, true),
            player("two", PlaybackState::Playing, true),
        ];
        let mut model = automatic_model(players.clone());
        model.select_player("two".into());
        model.apply_snapshot(MediaSnapshot {
            players,
            playback_changes: vec![("one".into(), PlaybackState::Unknown)],
        });
        assert_eq!(model.selected_player.as_deref(), Some("one"));
    }

    #[test]
    fn automatic_selection_refreshes_local_artwork_and_reuses_remote_covers() {
        for source in [
            ArtworkSource::Local("/music/cover".into()),
            ArtworkSource::Remote("https://example.com/cover".into()),
        ] {
            let mut one = player("one", PlaybackState::Playing, true);
            one.now_playing.artwork_source = Some(source.clone());
            let mut two = one.clone();
            two.id = "two".into();
            two.now_playing.state = PlaybackState::Paused;
            let mut model = automatic_model(vec![one.clone(), two.clone()]);
            let old_key = model.artwork_key().unwrap();
            assert!(model.apply_artwork(&old_key, artwork()));
            two.now_playing.state = PlaybackState::Playing;
            model.apply_snapshot(snapshot(vec![one, two]));
            assert_eq!(model.selected_player.as_deref(), Some("two"));
            if matches!(source, ArtworkSource::Local(_)) {
                assert!(model.artwork.is_none());
                assert!(model.album_color.is_none());
                assert!(!model.apply_artwork(&old_key, artwork()));
                assert!(model.apply_artwork(&model.artwork_key().unwrap(), artwork()));
            } else {
                assert!(model.artwork.is_some());
            }
            assert_eq!(model.album_color, artwork().color);
        }
    }

    #[test]
    fn selects_playing_player_before_other_players() {
        let model = AppModel::new(
            AppSettings::default(),
            snapshot(vec![
                player("paused", PlaybackState::Paused, true),
                player("playing", PlaybackState::Playing, true),
            ]),
        );

        assert_eq!(model.selected_player.as_deref(), Some("playing"));
    }

    #[test]
    fn selects_player_with_metadata_before_empty_player() {
        let model = AppModel::new(
            AppSettings::default(),
            snapshot(vec![
                player("empty", PlaybackState::Stopped, false),
                player("paused", PlaybackState::Paused, true),
            ]),
        );

        assert_eq!(model.selected_player.as_deref(), Some("paused"));
        assert!(model.has_active_media());
    }

    #[test]
    fn preserves_selection_until_player_disappears() {
        let mut model = AppModel::new(
            AppSettings::default(),
            snapshot(vec![
                player("one", PlaybackState::Playing, true),
                player("two", PlaybackState::Paused, true),
            ]),
        );
        model.select_player("two".to_owned());
        model.apply_snapshot(snapshot(vec![
            player("one", PlaybackState::Playing, true),
            player("two", PlaybackState::Stopped, true),
        ]));
        assert_eq!(model.selected_player.as_deref(), Some("two"));

        model.apply_snapshot(snapshot(vec![player("one", PlaybackState::Paused, true)]));
        assert_eq!(model.selected_player.as_deref(), Some("one"));
    }

    #[test]
    fn paused_and_stopped_tracks_remain_visible_with_metadata() {
        for state in [PlaybackState::Paused, PlaybackState::Stopped] {
            let model = AppModel::new(
                AppSettings::default(),
                snapshot(vec![player("track", state, true)]),
            );
            assert!(model.has_active_media());
        }
    }

    #[test]
    fn popup_page_has_only_one_active_value() {
        let mut model = AppModel::new(AppSettings::default(), MediaSnapshot::default());
        model.set_popup_page(PopupPage::PlayerList);
        assert_eq!(model.popup_page, PopupPage::PlayerList);
        model.set_popup_page(PopupPage::Settings);
        assert_eq!(model.popup_page, PopupPage::Settings);
        model.set_popup_page(PopupPage::Main);
        assert_eq!(model.popup_page, PopupPage::Main);
    }

    fn artwork() -> PreparedArtwork {
        PreparedArtwork {
            path: PathBuf::from("/cache/cover.png"),
            handle: cosmic::widget::icon::from_raster_pixels(1, 1, vec![220, 30, 30, 255]),
            color: Some(Color::from_rgb8(220, 30, 30)),
        }
    }

    #[test]
    fn repeated_updates_and_playback_changes_preserve_resolved_artwork() {
        for source in [
            ArtworkSource::Local("/music/cover".into()),
            ArtworkSource::Remote("https://example.com/cover".into()),
        ] {
            let mut current = player("player", PlaybackState::Playing, true);
            current.now_playing.artwork_source = Some(source.clone());
            let mut model = AppModel::new(AppSettings::default(), snapshot(vec![current.clone()]));
            assert!(model.apply_artwork(&model.artwork_key().unwrap(), artwork()));
            for state in [
                PlaybackState::Playing,
                PlaybackState::Paused,
                PlaybackState::Stopped,
            ] {
                current.now_playing.state = state;
                model.apply_snapshot(snapshot(vec![current.clone()]));
                assert_eq!(model.artwork.as_ref().unwrap().path, artwork().path);
                assert_eq!(model.album_color, artwork().color);
            }
        }
    }

    #[test]
    fn source_changes_clear_artwork_and_reject_stale_results() {
        let mut current = player("player", PlaybackState::Playing, true);
        let source = ArtworkSource::Remote("https://example.com/a".into());
        current.now_playing.artwork_source = Some(source.clone());
        let mut model = AppModel::new(AppSettings::default(), snapshot(vec![current.clone()]));
        model.apply_artwork(&source.clone().into(), artwork());
        for next in [Some(ArtworkSource::Local("/music/b".into())), None] {
            current.now_playing.artwork_source = next;
            model.apply_snapshot(snapshot(vec![current.clone()]));
            assert!(model.artwork.is_none());
            assert!(model.album_color.is_none());
            assert!(!model.apply_artwork(&source.clone().into(), artwork()));
        }
    }

    #[test]
    fn album_color_settings_reuse_processed_color_and_artwork() {
        let source = ArtworkSource::Remote("https://example.com/a".into());
        let mut current = player("player", PlaybackState::Playing, true);
        current.now_playing.artwork_source = Some(source.clone());
        let mut model = AppModel::new(AppSettings::default(), snapshot(vec![current]));
        model.set_album_color_enabled(false);
        model.apply_artwork(&source.clone().into(), artwork());
        assert!(model.album_color.is_none());
        model.set_album_color_enabled(true);
        assert_eq!(model.album_color, artwork().color);
        model.set_album_color_enabled(false);
        assert!(model.album_color.is_none());
        assert!(model.artwork.is_some());
        let mut neutral = artwork();
        neutral.color = None;
        model.apply_artwork(&source.clone().into(), neutral);
        model.set_album_color_enabled(true);
        assert!(model.album_color.is_none());
    }
    #[test]
    fn reused_local_path_is_reloaded_for_a_new_track_and_rejects_old_results() {
        let mut current = player("player", PlaybackState::Playing, true);
        current.now_playing.artwork_source = Some(ArtworkSource::Local("/music/cover".into()));
        let mut model = AppModel::new(AppSettings::default(), snapshot(vec![current.clone()]));
        let old_key = model.artwork_key().unwrap();
        assert!(model.apply_artwork(&old_key, artwork()));
        current.now_playing.title = "Next track".into();
        model.apply_snapshot(snapshot(vec![current]));
        assert!(model.artwork.is_none());
        assert_ne!(model.artwork_key().unwrap(), old_key);
        assert!(!model.apply_artwork(&old_key, artwork()));
        assert!(model.apply_artwork(&model.artwork_key().unwrap(), artwork()));
    }
}
