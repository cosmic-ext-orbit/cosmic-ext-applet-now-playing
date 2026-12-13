use cosmic::app::Core;
use cosmic::iced::{Limits, Subscription, window, window::Id};
use cosmic::surface::action::{LiveSettings, app_popup, destroy_popup};
use cosmic::surface::surface_task;
use cosmic::{Action, Element, Task};

use crate::artwork::{self, ArtworkCache, DownloadCompletion, Resolution};
use crate::media::{self, MediaCommand};
use crate::model::{AppModel, MediaSnapshot, PopupPage};
use crate::{settings, ui};

const ID: &str = "com.github.DiegoMMR.CosmicExtAppletNowPlaying";

pub struct Window {
    core: Core,
    popup: Option<Id>,
    model: AppModel,
    artwork_cache: Option<ArtworkCache>,
}

#[derive(Clone, Debug)]
pub enum Message {
    TogglePopup,
    ShowMain,
    ShowPlayerList,
    ShowSettings,
    SetAutomaticPlayerSwitching(bool),
    SetAlbumColorEnabled(bool),
    SetPreviousControlEnabled(bool),
    SetSeekBackwardControlEnabled(bool),
    SetSeekForwardControlEnabled(bool),
    SetPlayControlEnabled(bool),
    SetNextControlEnabled(bool),
    SelectPlayer(String),
    PopupClosed(Id),
    MediaChanged(MediaSnapshot),
    ArtworkLoaded(DownloadCompletion),
    RetryArtwork,
    PreviousTrack,
    SeekBackward,
    SeekForward,
    TogglePlayPause,
    NextTrack,
}

impl cosmic::Application for Window {
    type Executor = cosmic::SingleThreadExecutor;
    type Flags = ();
    type Message = Message;
    const APP_ID: &'static str = ID;

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn init(core: Core, _flags: Self::Flags) -> (Self, Task<Action<Self::Message>>) {
        let model = AppModel::new(settings::load(), media::initial_snapshot());
        let artwork_cache = match ArtworkCache::new() {
            Ok(cache) => Some(cache),
            Err(error) => {
                eprintln!("{error}");
                None
            }
        };
        let mut window = Self {
            core,
            popup: None,
            model,
            artwork_cache,
        };
        let task = window.resolve_artwork();
        (window, task)
    }

    fn on_close_requested(&self, id: window::Id) -> Option<Message> {
        Some(Message::PopupClosed(id))
    }

    fn update(&mut self, message: Message) -> Task<Action<Self::Message>> {
        match message {
            Message::TogglePopup => return self.toggle_popup(),
            Message::ShowMain => self.model.set_popup_page(PopupPage::Main),
            Message::ShowPlayerList => self.model.set_popup_page(PopupPage::PlayerList),
            Message::ShowSettings => self.model.set_popup_page(PopupPage::Settings),
            Message::SetAutomaticPlayerSwitching(enabled) => {
                self.model.settings.automatic_player_switching = enabled;
                self.save_settings();
            }
            Message::SetAlbumColorEnabled(enabled) => {
                self.model.set_album_color_enabled(enabled);
                self.save_settings();
            }
            Message::SetPreviousControlEnabled(enabled) => {
                self.model.set_previous_control_enabled(enabled);
                self.save_settings();
            }
            Message::SetSeekBackwardControlEnabled(enabled) => {
                self.model.set_seek_backward_control_enabled(enabled);
                self.save_settings();
            }
            Message::SetSeekForwardControlEnabled(enabled) => {
                self.model.set_seek_forward_control_enabled(enabled);
                self.save_settings();
            }
            Message::SetPlayControlEnabled(enabled) => {
                self.model.set_play_control_enabled(enabled);
                self.save_settings();
            }
            Message::SetNextControlEnabled(enabled) => {
                self.model.set_next_control_enabled(enabled);
                self.save_settings();
            }
            Message::SelectPlayer(id) => {
                self.model.select_player(id);
                self.model.set_popup_page(PopupPage::Main);
                return self.refresh_media();
            }
            Message::PopupClosed(id) => {
                if self.popup == Some(id) {
                    self.popup = None;
                    self.model.set_popup_page(PopupPage::Main);
                }
            }
            Message::MediaChanged(snapshot) => {
                self.model.apply_snapshot(snapshot);
                return self.refresh_media();
            }
            Message::RetryArtwork => return self.resolve_artwork(),
            Message::ArtworkLoaded(completion) => {
                self.finish_artwork_download(&completion);
                return self.resolve_artwork();
            }
            Message::PreviousTrack => self.run_media_command(MediaCommand::Previous),
            Message::TogglePlayPause => {
                self.run_media_command(MediaCommand::TogglePlayPause);
            }
            Message::SeekBackward => self.run_media_command(MediaCommand::SeekBackward),
            Message::SeekForward => self.run_media_command(MediaCommand::SeekForward),
            Message::NextTrack => self.run_media_command(MediaCommand::Next),
        }

        Task::none()
    }

    fn subscription(&self) -> Subscription<Self::Message> {
        let media = media::subscription().map(Message::MediaChanged);
        let retry_pending = self.model.artwork.is_none()
            && self.model.artwork_key().is_some_and(|source| {
                self.artwork_cache
                    .as_ref()
                    .is_some_and(|cache| cache.retry_pending(&source))
            });
        if retry_pending {
            Subscription::batch([
                media,
                cosmic::iced::time::every(artwork::RETRY_COOLDOWN).map(|_| Message::RetryArtwork),
            ])
        } else {
            media
        }
    }

    fn view(&self) -> Element<'_, Message> {
        ui::panel(&self.core, &self.model)
    }

    fn view_window(&self, _id: Id) -> Element<'_, Message> {
        ui::popup(&self.core, &self.model)
    }
}

impl Window {
    fn refresh_media(&mut self) -> Task<Action<Message>> {
        if !self.model.has_active_media()
            && let Some(popup) = self.popup.take()
        {
            self.model.set_popup_page(PopupPage::Main);
            return surface_task(destroy_popup(popup));
        }
        self.resolve_artwork()
    }

    fn resolve_artwork(&mut self) -> Task<Action<Message>> {
        let Some(source) = self.model.artwork_key() else {
            return Task::none();
        };
        if self.model.artwork.is_some() {
            return Task::none();
        }
        let Some(cache) = self.artwork_cache.as_mut() else {
            return Task::none();
        };

        match cache.resolve(&source) {
            Resolution::Cached(artwork) => {
                self.model.apply_artwork(&source, artwork);
                Task::none()
            }
            Resolution::Pending => Task::none(),
            Resolution::Download(request) => artwork_download_task(request),
        }
    }

    fn finish_artwork_download(&mut self, completion: &DownloadCompletion) {
        let is_current = self.model.artwork_key().as_ref() == Some(&completion.key);
        if let Err(error) = &completion.result {
            eprintln!("unable to load artwork {:?}: {error}", completion.key);
        }

        let Some(cache) = self.artwork_cache.as_mut() else {
            return;
        };
        if let Some(artwork) = cache.complete(completion, is_current) {
            self.model.apply_artwork(&completion.key, artwork);
        }
    }

    fn toggle_popup(&mut self) -> Task<Action<Message>> {
        if let Some(popup) = self.popup.take() {
            self.model.set_popup_page(PopupPage::Main);
            return surface_task(destroy_popup(popup));
        }

        let Some(parent) = self.core.main_window_id() else {
            eprintln!("unable to open popup: main applet window is unavailable");
            return Task::none();
        };

        surface_task(app_popup::<Window>(
            |_| LiveSettings::default(),
            move |state: &mut Window| {
                let popup = Id::unique();
                let mut popup_settings = state
                    .core
                    .applet
                    .get_popup_settings(parent, popup, None, None, None);
                popup_settings.positioner.size_limits = Limits::NONE
                    .max_width(370.0)
                    .min_width(200.0)
                    .min_height(200.0)
                    .max_height(1080.0);
                state.popup = Some(popup);

                popup_settings
            },
            Some(Box::new(|state: &Window| {
                ui::popup(&state.core, &state.model).map(cosmic::Action::App)
            })),
        ))
    }

    fn run_media_command(&self, command: MediaCommand) {
        media::enqueue_command(self.model.selected_player.as_deref(), command);
    }

    fn save_settings(&self) {
        if let Err(error) = settings::save(self.model.settings) {
            eprintln!("unable to save settings: {error}");
        }
    }
}

fn artwork_download_task(request: artwork::DownloadRequest) -> Task<Action<Message>> {
    let source = request.key.clone();
    let (sender, receiver) = cosmic::iced::futures::channel::oneshot::channel();
    let spawned = std::thread::Builder::new()
        .name("artwork".to_owned())
        .spawn(move || {
            let _ = sender.send(artwork::download(request));
        });

    Task::perform(
        async move {
            let result = match spawned {
                Ok(_) => receiver
                    .await
                    .map_err(|_| "artwork worker stopped unexpectedly".to_owned()),
                Err(error) => Err(format!("unable to start artwork worker: {error}")),
            };
            result.unwrap_or_else(|error| DownloadCompletion {
                key: source,
                result: Err(error),
            })
        },
        |completion| cosmic::Action::App(Message::ArtworkLoaded(completion)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{NowPlayingData, PlayerInfo};

    #[test]
    fn selecting_an_empty_player_closes_and_resets_the_popup() {
        let mut playing = NowPlayingData::nothing_playing();
        playing.has_usable_metadata = true;
        let model = AppModel::new(
            settings::AppSettings::default(),
            MediaSnapshot {
                players: vec![
                    PlayerInfo {
                        id: "playing".into(),
                        identity: "Playing".into(),
                        now_playing: playing,
                    },
                    PlayerInfo {
                        id: "empty".into(),
                        identity: "Empty".into(),
                        now_playing: NowPlayingData::nothing_playing(),
                    },
                ],
                ..MediaSnapshot::default()
            },
        );
        let mut window = Window {
            core: Core::default(),
            popup: Some(Id::unique()),
            model,
            artwork_cache: None,
        };
        window.model.set_popup_page(PopupPage::PlayerList);
        let _ = cosmic::Application::update(&mut window, Message::SelectPlayer("empty".into()));
        assert_eq!(window.model.selected_player.as_deref(), Some("empty"));
        assert!(!window.model.has_active_media());
        assert!(window.popup.is_none());
        assert_eq!(window.model.popup_page, PopupPage::Main);
    }
}
