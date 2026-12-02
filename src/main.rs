use gpui_kit::component::TitleBar;
use gpui_kit::component::{ActiveTheme as _, Theme};
use gpui_kit::*;

struct Shell;

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .child(TitleBar::new().child("Weft"))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(cx.theme().muted_foreground)
                    .child("Open a waveform to get started"),
            )
    }
}

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            let (window, _) = gpui_kit::open_window(TitleBar::window_options(), cx, |_, cx| {
                cx.new(|_| Shell)
            })
            .expect("failed to open window");
            window
                .update(cx, |_, window, cx| Theme::sync_system_appearance(Some(window), cx))
                .ok();
            cx.activate(true);
        });
}
