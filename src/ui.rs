use cosmic::Element;
use cosmic::app::Core;
use cosmic::iced::advanced::text::{Ellipsize, EllipsizeHeightLimit, Wrapping};
use cosmic::iced::{ContentFit, Length};
use cosmic::widget::{
    Column, Row, button, button::Catalog, icon, mouse_area, scrollable, settings, text, toggler,
};

use crate::fl;
use crate::model::{AppModel, PlaybackState, PopupPage};
use crate::style::{applet_button, shift_color};
use crate::window::Message;

pub fn panel<'a>(core: &Core, model: &'a AppModel) -> Element<'a, Message> {
    if !model.has_active_media() {
        return core.applet.autosize_window(text("")).into();
    }

    if !core.applet.is_horizontal() {
        return core
            .applet
            .autosize_window(vertical_panel(core, model))
            .into();
    }

    let size = core.applet.suggested_size(true);
    let padding = core.applet.suggested_padding(true);
    let mut content = Row::new()
        .spacing(padding.0)
        .padding([0, padding.0])
        .align_y(cosmic::iced::alignment::Vertical::Center);

    if model.settings.previous_control_enabled {
        content = content.push(
            mouse_area(icon::from_name("media-skip-backward-symbolic").size(size.0))
                .on_press(Message::PreviousTrack),
        );
    }
    if model.settings.seek_backward_control_enabled {
        content = content.push(seek_control(core, model, false));
    }
    if model.settings.play_control_enabled {
        content = content.push(
            mouse_area(icon::from_name(transport_icon(model)).size(size.0))
                .on_press(Message::TogglePlayPause),
        );
    }
    if model.settings.seek_forward_control_enabled {
        content = content.push(seek_control(core, model, true));
    }
    if model.settings.next_control_enabled {
        content = content.push(
            mouse_area(icon::from_name("media-skip-forward-symbolic").size(size.0))
                .on_press(Message::NextTrack),
        );
    }

    content = content.push(
        text(model.now_playing.text.as_str())
            .size(size.0.saturating_sub(1))
            .width(Length::Fixed(260.0))
            .wrapping(Wrapping::None)
            .ellipsize(Ellipsize::End(EllipsizeHeightLimit::Lines(1))),
    );

    let button = button::custom(content)
        .width(Length::Shrink)
        .height(Length::Shrink)
        .name(fl!("now-playing"))
        .class(panel_button_style(model.album_color))
        .on_press(Message::TogglePopup);

    core.applet.autosize_window(button).into()
}

// Use separate native applet buttons so each enabled control has its own hit
// target, without nesting transport controls inside the popup button.
fn vertical_panel(core: &Core, model: &AppModel) -> Element<'static, Message> {
    let panel_button = |icon_name: &'static str, label: String, message| {
        core.applet
            .icon_button(icon_name)
            .name(label)
            .class(panel_button_style(model.album_color))
            .on_press(message)
    };
    let mut content = Column::new()
        .align_x(cosmic::iced::Alignment::Center)
        .push(panel_button(
            "audio-x-generic-symbolic",
            fl!("now-playing"),
            Message::TogglePopup,
        ));

    if model.settings.previous_control_enabled {
        content = content.push(panel_button(
            "media-skip-backward-symbolic",
            fl!("previous-track"),
            Message::PreviousTrack,
        ));
    }
    if model.settings.seek_backward_control_enabled {
        content = content.push(seek_control(core, model, false));
    }
    if model.settings.play_control_enabled {
        content = content.push(panel_button(
            transport_icon(model),
            fl!("toggle-play-pause"),
            Message::TogglePlayPause,
        ));
    }
    if model.settings.seek_forward_control_enabled {
        content = content.push(seek_control(core, model, true));
    }
    if model.settings.next_control_enabled {
        content = content.push(panel_button(
            "media-skip-forward-symbolic",
            fl!("next-track"),
            Message::NextTrack,
        ));
    }

    content.into()
}

fn seek_control(core: &Core, model: &AppModel, forward: bool) -> Element<'static, Message> {
    let (icon_bytes, label, message) = if forward {
        (
            include_bytes!("../res/icons/symbolic/seek-forward-10-symbolic.svg").as_slice(),
            fl!("seek-forward-tooltip"),
            Message::SeekForward,
        )
    } else {
        (
            include_bytes!("../res/icons/symbolic/seek-backward-10-symbolic.svg").as_slice(),
            fl!("seek-backward-tooltip"),
            Message::SeekBackward,
        )
    };
    // Embed both assets for native and Flatpak builds; symbolic handles let
    // COSMIC apply the active theme's foreground color to the SVGs.
    let seek_icon = icon::from_svg_bytes(icon_bytes).symbolic(true);
    let control = core
        .applet
        .icon_button_from_handle(seek_icon)
        .name(label)
        .class(panel_button_style(model.album_color))
        .on_press(message);
    // Match the existing inline icons' footprint on horizontal panels.
    let control = if core.applet.is_horizontal() {
        let size = core.applet.suggested_size(true);
        control
            .padding(0)
            .width(Length::Fixed(f32::from(size.0)))
            .height(Length::Fixed(f32::from(size.1)))
    } else {
        control
    };
    control.into()
}

fn panel_button_style(album_color: Option<cosmic::iced::Color>) -> cosmic::theme::Button {
    cosmic::theme::Button::Custom {
        active: Box::new(move |focused, theme| {
            let base = theme.active(focused, false, &cosmic::theme::Button::AppletIcon);
            applet_button(base, album_color)
        }),
        disabled: Box::new(move |theme| {
            let base = theme.disabled(&cosmic::theme::Button::AppletIcon);
            applet_button(base, album_color)
        }),
        hovered: Box::new(move |focused, theme| {
            let base = theme.hovered(focused, false, &cosmic::theme::Button::AppletIcon);
            applet_button(base, album_color.map(|color| shift_color(color, 0.07)))
        }),
        pressed: Box::new(move |focused, theme| {
            let base = theme.pressed(focused, false, &cosmic::theme::Button::AppletIcon);
            applet_button(base, album_color.map(|color| shift_color(color, -0.08)))
        }),
    }
}

pub fn popup<'a>(core: &Core, model: &'a AppModel, height: Option<f32>) -> Element<'a, Message> {
    if !model.has_active_media() {
        return core.applet.popup_container(text("")).into();
    }

    let content = match model.popup_page {
        PopupPage::Main => main_popup(core, model),
        PopupPage::PlayerList => player_list(core, model),
        PopupPage::Settings => settings_page(core, model),
    };

    let popup = core.applet.popup_container(content);
    if model.popup_page == PopupPage::Main {
        popup.into()
    } else {
        popup.max_height(height.unwrap_or(480.0).min(480.0)).into()
    }
}

fn main_popup<'a>(core: &Core, model: &'a AppModel) -> Element<'a, Message> {
    let size = core.applet.suggested_size(true);
    let padding = core.applet.suggested_padding(true);
    let artwork_size = size.0.saturating_mul(4);

    let player_selector: Element<'_, Message> = if model.players.len() > 1 {
        accessible_icon_button_without_tooltip(
            "view-list-symbolic",
            size.0,
            fl!("select-player"),
            Message::ShowPlayerList,
        )
    } else {
        text("").width(Length::Fixed(f32::from(size.0))).into()
    };

    let header = Row::new()
        .width(Length::Fill)
        .align_y(cosmic::iced::alignment::Vertical::Center)
        .push(player_selector)
        .push(text("").width(Length::Fill))
        .push(accessible_icon_button_without_tooltip(
            "preferences-system-symbolic",
            size.0,
            fl!("settings"),
            Message::ShowSettings,
        ));

    let artwork = model.artwork.as_ref().map_or_else(
        || {
            icon::from_name("audio-x-generic-symbolic")
                .size(artwork_size)
                .icon()
                .height(Length::Fixed(f32::from(artwork_size)))
                .width(Length::Fixed(f32::from(artwork_size)))
                .content_fit(ContentFit::Contain)
        },
        |artwork| {
            icon::icon(artwork.handle.clone())
                .height(Length::Fixed(f32::from(artwork_size)))
                .width(Length::Fixed(f32::from(artwork_size)))
                .content_fit(ContentFit::Contain)
        },
    );

    let media_info = Column::new()
        .spacing(4)
        .push(
            text(model.now_playing.title.as_str())
                .size(size.0.saturating_sub(1))
                .width(Length::Fill)
                .wrapping(Wrapping::WordOrGlyph),
        )
        .push(
            text(model.now_playing.artist.as_str())
                .size(size.0.saturating_sub(3))
                .width(Length::Fill)
                .wrapping(Wrapping::WordOrGlyph),
        );

    let media_row = Row::new()
        .spacing(12)
        .align_y(cosmic::iced::alignment::Vertical::Center)
        .push(artwork)
        .push(media_info.width(Length::Fill));

    let controls = Row::new()
        .spacing(padding.0)
        .align_y(cosmic::iced::alignment::Vertical::Center)
        .push(accessible_icon_button_without_tooltip(
            "media-skip-backward-symbolic",
            size.0 + 4,
            fl!("previous-track"),
            Message::PreviousTrack,
        ))
        .push(accessible_icon_button_without_tooltip(
            transport_icon(model),
            size.0 + 4,
            fl!("toggle-play-pause"),
            Message::TogglePlayPause,
        ))
        .push(accessible_icon_button_without_tooltip(
            "media-skip-forward-symbolic",
            size.0 + 4,
            fl!("next-track"),
            Message::NextTrack,
        ));

    Column::new()
        .padding(12)
        .spacing(12)
        .align_x(cosmic::iced::Alignment::Center)
        .push(header)
        .push(media_row)
        .push(controls)
        .into()
}

fn player_list<'a>(core: &Core, model: &'a AppModel) -> Element<'a, Message> {
    let size = core.applet.suggested_size(true);
    let header = page_header(size.0, fl!("select-player"));
    let list =
        model
            .players
            .iter()
            .enumerate()
            .fold(Column::new().spacing(4), |list, (index, player)| {
                let selected = model.selected_player.as_deref() == Some(player.id.as_str());
                let marker: Element<'_, Message> = if selected {
                    icon::from_name("emblem-ok-symbolic")
                        .size(size.0.saturating_sub(2))
                        .into()
                } else {
                    text("").width(Length::Fixed(f32::from(size.0))).into()
                };
                let list = if index > 0 {
                    list.push(
                        cosmic::widget::divider::horizontal::light()
                            .height(1.0)
                            .width(Length::Fill),
                    )
                } else {
                    list
                };

                list.push(
                    button::custom(
                        Row::new()
                            .spacing(8)
                            .align_y(cosmic::iced::alignment::Vertical::Center)
                            .push(marker)
                            .push(
                                Column::new()
                                    .spacing(1)
                                    .push(
                                        text(player.identity.as_str())
                                            .wrapping(Wrapping::WordOrGlyph),
                                    )
                                    .push(
                                        text(player.track())
                                            .size(size.0.saturating_sub(3))
                                            .wrapping(Wrapping::WordOrGlyph),
                                    )
                                    .width(Length::Fill),
                            ),
                    )
                    .width(Length::Fill)
                    .name(format!("{}: {}", fl!("select-player"), player.identity))
                    .selected(selected)
                    .class(cosmic::theme::Button::ListItem([4.0; 4]))
                    .on_press(Message::SelectPlayer(player.id.clone())),
                )
            });

    Column::new()
        .spacing(12)
        .padding(12)
        .push(header)
        .push(scrollable(list).height(Length::Shrink))
        .into()
}

fn settings_page<'a>(core: &Core, model: &'a AppModel) -> Element<'a, Message> {
    let size = core.applet.suggested_size(true);
    let items = Column::new()
        .spacing(12)
        .push(setting_item(
            fl!("automatically-switch-players"),
            toggler(model.settings.automatic_player_switching)
                .on_toggle(Message::SetAutomaticPlayerSwitching),
        ))
        .push(setting_item(
            fl!("use-album-colors"),
            toggler(model.settings.album_color_enabled).on_toggle(Message::SetAlbumColorEnabled),
        ))
        .push(setting_item(
            fl!("previous-track"),
            toggler(model.settings.previous_control_enabled)
                .on_toggle(Message::SetPreviousControlEnabled),
        ))
        .push(setting_item(
            fl!("seek-backward"),
            toggler(model.settings.seek_backward_control_enabled)
                .on_toggle(Message::SetSeekBackwardControlEnabled),
        ))
        .push(setting_item(
            fl!("toggle-play-pause"),
            toggler(model.settings.play_control_enabled).on_toggle(Message::SetPlayControlEnabled),
        ))
        .push(setting_item(
            fl!("seek-forward"),
            toggler(model.settings.seek_forward_control_enabled)
                .on_toggle(Message::SetSeekForwardControlEnabled),
        ))
        .push(setting_item(
            fl!("next-track"),
            toggler(model.settings.next_control_enabled).on_toggle(Message::SetNextControlEnabled),
        ));
    Column::new()
        .spacing(12)
        .padding(12)
        .push(page_header(size.0, fl!("settings")))
        .push(scrollable(items).height(Length::Shrink))
        .into()
}

fn setting_item<'a>(
    label: String,
    control: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    settings::item_row(vec![
        text(label)
            .width(Length::Fill)
            .wrapping(Wrapping::WordOrGlyph)
            .into(),
        control.into(),
    ])
    .into()
}

fn page_header(size: u16, title: String) -> Element<'static, Message> {
    Row::new()
        .width(Length::Fill)
        .align_y(cosmic::iced::alignment::Vertical::Center)
        .push(accessible_icon_button_without_tooltip(
            "go-previous-symbolic",
            size,
            fl!("back"),
            Message::ShowMain,
        ))
        .push(text(title).size(size))
        .push(text("").width(Length::Fill))
        .into()
}

fn accessible_icon_button_without_tooltip(
    icon_name: &str,
    size: u16,
    label: String,
    message: Message,
) -> Element<'static, Message> {
    button::icon(icon::from_name(icon_name.to_owned()).size(size))
        .name(label)
        .on_press(message)
        .into()
}

fn transport_icon(model: &AppModel) -> &'static str {
    match model.now_playing.state {
        PlaybackState::Playing => "media-playback-pause-symbolic",
        PlaybackState::Paused | PlaybackState::Stopped | PlaybackState::Unknown => {
            "media-playback-start-symbolic"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MediaSnapshot, NowPlayingData, PlayerInfo};
    use crate::settings::AppSettings;
    use cosmic::iced::advanced::{renderer::Headless, widget::Tree};
    use cosmic::iced::{Font, Limits, Size};

    fn renderer() -> cosmic::Renderer {
        cosmic::iced::futures::executor::block_on(<cosmic::Renderer as Headless>::new(
            Font::default(),
            16.0.into(),
            Some("tiny-skia"),
        ))
        .expect("software renderer")
    }

    fn layout(
        element: &mut Element<'_, Message>,
        renderer: &cosmic::Renderer,
        height: f32,
    ) -> cosmic::iced::advanced::layout::Node {
        let mut tree = Tree::new(element.as_widget());
        element.as_widget_mut().layout(
            &mut tree,
            renderer,
            &Limits::new(Size::ZERO, Size::new(360.0, height)),
        )
    }

    fn has_overflowing_child(node: &cosmic::iced::advanced::layout::Node) -> bool {
        node.children().iter().any(|child| {
            child.bounds().height > node.bounds().height + 1.0 || has_overflowing_child(child)
        })
    }

    #[test]
    fn large_player_lists_and_settings_fit_short_viewports_and_scroll() {
        let renderer = renderer();
        let core = Core::default();
        let players = (0..30)
            .map(|index| PlayerInfo {
                id: index.to_string(),
                identity: "Long player name without truncation ".repeat(4),
                now_playing: NowPlayingData {
                    has_usable_metadata: true,
                    title: "Long title ".repeat(8),
                    text: "Long title and artist ".repeat(8),
                    ..NowPlayingData::nothing_playing()
                },
            })
            .collect();
        let mut model = AppModel::new(
            AppSettings::default(),
            MediaSnapshot {
                players,
                ..MediaSnapshot::default()
            },
        );
        for page in [PopupPage::PlayerList, PopupPage::Settings] {
            model.set_popup_page(page);
            let mut element = popup(&core, &model, Some(180.0));
            let node = layout(&mut element, &renderer, 180.0);
            assert!(node.bounds().height <= 180.0, "{page:?} exceeds viewport");
            assert!(
                has_overflowing_child(&node),
                "{page:?} should retain scrollable content"
            );
        }
        let mut element = popup(&core, &model, None);
        let node = layout(&mut element, &renderer, 1000.0);
        assert!(
            node.bounds().height < 480.0,
            "normal settings should shrink to their content"
        );
    }

    #[test]
    fn long_setting_labels_wrap_without_pushing_the_toggle_outside_the_row() {
        let renderer = renderer();
        let mut element =
            setting_item("A long translated setting label ".repeat(10), toggler(true));
        let node = layout(&mut element, &renderer, 1000.0);
        assert!(node.bounds().height > 30.0);
        assert!(
            node.children()
                .iter()
                .all(|child| child.bounds().x + child.bounds().width <= node.bounds().width + 1.0)
        );
    }
}
