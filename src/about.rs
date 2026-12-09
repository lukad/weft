//! The About window: the icon, the version and where Weft lives.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::link::Link;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, TitleBar, v_flex};
use gpui_kit::*;

use crate::actions::{ABOUT_CONTEXT, CloseWindow};

/// The app icon, drawn this many points wide.
const ICON_SIZE: f32 = 96.;
const ICON_SVG: &[u8] = include_bytes!("../assets/icon/weft.svg");

/// The icon as last rendered, and the scale factor it was rendered for.
struct RenderedIcon(f32, Arc<RenderImage>);

impl Global for RenderedIcon {}

/// The icon at `scale`. It is rendered here rather than loaded as an image
/// asset, which loads in the background and leaves the first frames of the
/// window without it. Rendering takes about 5 ms, once per scale factor.
fn icon(scale: f32, cx: &mut App) -> Option<Arc<RenderImage>> {
    if let Some(RenderedIcon(s, image)) = cx.try_global::<RenderedIcon>()
        && *s == scale
    {
        return Some(image.clone());
    }
    let side = DevicePixels((ICON_SIZE * scale).ceil() as i32);
    let renderer = cx.svg_renderer();
    let rendered = renderer
        .parse_svg(ICON_SVG)
        .and_then(|svg| renderer.render_parsed(&svg, SvgSize::ExactSize(size(side, side))));
    match rendered {
        Ok(image) => {
            cx.set_global(RenderedIcon(scale, image.clone()));
            Some(image)
        }
        Err(e) => {
            log::error!("could not render the app icon: {e}");
            None
        }
    }
}

const VERSION: &str = env!("CARGO_PKG_VERSION");
const HOMEPAGE: &str = env!("CARGO_PKG_HOMEPAGE");
const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");

/// The open About window, so a second request brings it forward.
struct AboutWindow(AnyWindowHandle);

impl Global for AboutWindow {}

pub fn open(cx: &mut App) {
    if let Some(handle) = cx.try_global::<AboutWindow>().map(|w| w.0)
        && cx.windows().iter().any(|w| w.window_id() == handle.window_id())
    {
        // Deferred: from the About window's own menu or keys the window is
        // busy dispatching the action, and updating it now would fail.
        cx.defer(move |cx| {
            handle.update(cx, |_, window, _| window.activate_window()).ok();
        });
        return;
    }
    let mut options = TitleBar::window_options();
    options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
        None,
        size(px(340.), px(350.)),
        cx,
    )));
    options.is_resizable = false;
    options.is_minimizable = false;
    let opening = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| AboutView::new(window, cx)));
    cx.spawn(async move |cx| match opening.await {
        Ok((handle, view)) => cx.update(|cx| {
            cx.set_global(AboutWindow(handle));
            handle
                .update(cx, |_, window, cx| {
                    window.set_window_title("About Weft");
                    view.read(cx).focus.clone().focus(window, cx);
                })
                .ok();
        }),
        Err(e) => log::error!("could not open the About window: {e:#}"),
    })
    .detach();
}

struct AboutView {
    focus: FocusHandle,
    /// Set while the version shows that it was copied, and puts that back.
    copied: Option<Task<()>>,
}

impl AboutView {
    fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            copied: None,
        }
    }

    /// Copies the version for a bug report and says so for a moment.
    fn copy_version(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(format!("Weft {VERSION}")));
        self.copied = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1500)).await;
            this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

impl Render for AboutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let icon = icon(window.scale_factor(), cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let foreground = theme.foreground;
        let link =
            |id: &'static str, label: &'static str, url: &'static str| Link::new(id).href(url).text_sm().child(label);
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .key_context(ABOUT_CONTEXT)
            .track_focus(&self.focus)
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .child(TitleBar::new().bg(theme.background))
            .child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .px_6()
                    .pb_6()
                    .gap_1()
                    .child(match icon {
                        Some(icon) => img(icon).size(px(ICON_SIZE)).mb_2().into_any_element(),
                        None => div().size(px(ICON_SIZE)).mb_2().into_any_element(),
                    })
                    .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child("Weft"))
                    .child(
                        div()
                            .id("about-version")
                            .text_sm()
                            .text_color(muted)
                            .cursor_pointer()
                            .hover(move |s| s.text_color(foreground))
                            .tooltip(|window, cx| Tooltip::new("Copy version").build(window, cx))
                            .on_click(cx.listener(|this, _, _, cx| this.copy_version(cx)))
                            .child(match self.copied {
                                Some(_) => "Copied".to_string(),
                                None => format!("Version {VERSION}"),
                            }),
                    )
                    .child(
                        div()
                            .mt_3()
                            .text_sm()
                            .text_center()
                            .child(env!("CARGO_PKG_DESCRIPTION").to_string() + " for VCD, FST and GHW files."),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_4()
                            .mt_3()
                            .child(link("about-homepage", "Website", HOMEPAGE))
                            .child(link("about-source", "Source code", REPOSITORY))
                            .child(link(
                                "about-changelog",
                                "Changelog",
                                concat!(env!("CARGO_PKG_REPOSITORY"), "/blob/main/CHANGELOG.md"),
                            )),
                    )
                    .child(
                        div()
                            .mt_auto()
                            .text_xs()
                            .text_color(muted)
                            .text_center()
                            .child("Licensed under MIT or Apache-2.0."),
                    ),
            )
    }
}
