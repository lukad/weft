//! The Settings window, built from the kit's settings view. Every field
//! reads and writes the global `Store`, and the workspace observes the store
//! to apply changes while the window is open.

use gpui_kit::component::setting::{
    NumberFieldOptions, SettingField, SettingGroup, SettingItem, SettingPage, Settings as SettingsView,
};
use gpui_kit::component::{ActiveTheme as _, TitleBar, v_flex};
use gpui_kit::*;
use weft_core::Radix;

use crate::actions::{CloseWindow, PREFERENCES_CONTEXT};
use crate::settings::{Settings, Store, ThemePreference};
use crate::update::Channel;

type Icon = gpui_kit::assets::IconName;

/// The open Settings window, so a second request brings it forward.
struct PreferencesWindow(AnyWindowHandle);

impl Global for PreferencesWindow {}

pub fn open(cx: &mut App) {
    if let Some(handle) = cx.try_global::<PreferencesWindow>().map(|w| w.0)
        && handle.update(cx, |_, window, _| window.activate_window()).is_ok()
    {
        return;
    }
    let mut options = TitleBar::window_options();
    options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
        None,
        size(px(760.), px(500.)),
        cx,
    )));
    options.window_min_size = Some(size(px(600.), px(380.)));
    options.is_minimizable = false;
    let opening = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| PreferencesView::new(window, cx)));
    cx.spawn(async move |cx| match opening.await {
        Ok((handle, view)) => cx.update(|cx| {
            cx.set_global(PreferencesWindow(handle));
            handle
                .update(cx, |_, window, cx| {
                    window.set_window_title("Settings");
                    view.read(cx).focus.clone().focus(window, cx);
                })
                .ok();
        }),
        Err(e) => log::error!("could not open Settings: {e:#}"),
    })
    .detach();
}

struct PreferencesView {
    focus: FocusHandle,
}

impl PreferencesView {
    fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
        }
    }
}

impl Render for PreferencesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .key_context(PREFERENCES_CONTEXT)
            .track_focus(&self.focus)
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .child(
                TitleBar::new().bg(theme.title_bar).child(
                    div()
                        .flex_1()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("Settings"),
                ),
            )
            .child(
                div().flex_1().min_h_0().child(
                    SettingsView::new("weft-preferences")
                        .sidebar_width(px(190.))
                        .pages(pages()),
                ),
            )
    }
}

fn pages() -> Vec<SettingPage> {
    let defaults = Settings::default();
    let mut general = SettingPage::new("General").icon(Icon::Palette).group(
        SettingGroup::new().title("Appearance").items([
            SettingItem::new(
                "Theme",
                SettingField::dropdown(
                    ThemePreference::ALL
                        .iter()
                        .map(|t| (t.key().into(), t.label().into()))
                        .collect(),
                    |cx| Store::settings(cx).theme.key().into(),
                    |key, cx| {
                        if let Some(theme) = ThemePreference::from_key(&key) {
                            Store::update_settings(cx, |s| s.theme = theme);
                        }
                    },
                )
                .default_value(defaults.theme.key()),
            )
            .description("Follow the system appearance, or always use light or dark."),
            SettingItem::new(
                "Row height",
                SettingField::number_input(
                    NumberFieldOptions {
                        min: 18.0,
                        max: 48.0,
                        step: 2.0,
                    },
                    |cx| Store::settings(cx).row_height() as f64,
                    |v, cx| Store::update_settings(cx, |s| s.row_height = v as f32),
                )
                .default_value(defaults.row_height as f64),
            )
            .description("Height of each waveform row, in points."),
        ]),
    );
    // A copy whose updates come from elsewhere never checks.
    if Channel::current().checks() {
        general = general.group(
            SettingGroup::new().title("Updates").item(
                SettingItem::new(
                    "Check for updates",
                    SettingField::switch(
                        |cx| Store::settings(cx).check_for_updates,
                        |v, cx| Store::update_settings(cx, |s| s.check_for_updates = v),
                    )
                    .default_value(defaults.check_for_updates),
                )
                .description("Look for a new version once a day. Weft asks before it installs one."),
            ),
        );
    }
    vec![
        general,
        SettingPage::new("Signals").icon(Icon::AudioWaveform).group(
            SettingGroup::new().title("New signals").item(
                SettingItem::new(
                    "Default radix",
                    SettingField::dropdown(
                        Radix::ALL
                            .iter()
                            .map(|r| (r.short().into(), r.label().into()))
                            .collect(),
                        |cx| Store::settings(cx).default_radix.short().into(),
                        |key, cx| {
                            if let Some(radix) = Radix::ALL.into_iter().find(|r| r.short() == key.as_ref()) {
                                Store::update_settings(cx, |s| s.default_radix = radix);
                            }
                        },
                    )
                    .default_value(defaults.default_radix.short()),
                )
                .description("How buses show their values when they are added. Each row can be changed later from its context menu."),
            ),
        ),
        SettingPage::new("Files").icon(Icon::FolderOpen).group(
            SettingGroup::new().title("Open files").items([
                SettingItem::new(
                    "Reload on change",
                    SettingField::switch(
                        |cx| Store::settings(cx).auto_reload,
                        |v, cx| Store::update_settings(cx, |s| s.auto_reload = v),
                    )
                    .default_value(defaults.auto_reload),
                )
                .description("Reload the waveform when the simulator writes it again. Signals, zoom and markers stay."),
                SettingItem::new(
                    "Restore view",
                    SettingField::switch(
                        |cx| Store::settings(cx).restore_views,
                        |v, cx| Store::update_settings(cx, |s| s.restore_views = v),
                    )
                    .default_value(defaults.restore_views),
                )
                .description("Bring back the signals, markers and zoom of a file when it is opened again."),
                SettingItem::new(
                    "Recent files",
                    SettingField::number_input(
                        NumberFieldOptions {
                            min: 1.0,
                            max: 40.0,
                            step: 1.0,
                        },
                        |cx| Store::settings(cx).recent_limit as f64,
                        |v, cx| Store::update_settings(cx, |s| s.recent_limit = v.round().max(1.0) as usize),
                    )
                    .default_value(defaults.recent_limit as f64),
                )
                .description("How many files Open Recent remembers."),
            ]),
        ),
    ]
}
