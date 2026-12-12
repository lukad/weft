//! The markers popover in the title bar: every marker with its time and its
//! distance from the cursor. Click to jump, rename or remove.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::actions::AddMarker;
use crate::document::Document;
use crate::theme::WaveColors;

type Icon = gpui_kit::assets::IconName;

/// The toolbar button and its list. `open` is owned by the workspace so the
/// Show Markers command can open it too.
pub fn markers_button(
    doc: Entity<Document>,
    open: bool,
    on_open_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let count = doc.read(cx).markers.len();
    Popover::new("markers")
        .anchor(Anchor::TopRight)
        .open(open)
        .on_open_change(on_open_change)
        .trigger(
            Button::new("markers-trigger")
                .ghost()
                .small()
                .icon(Icon::MapPin)
                .when(count > 0, |b| b.label(count.to_string()))
                .accessibility_label(match count {
                    0 => "Markers".to_string(),
                    1 => "Markers, 1 marker".to_string(),
                    n => format!("Markers, {n} markers"),
                })
                .tooltip("Markers"),
        )
        .content(move |_, _, cx| markers_list(&doc, cx).into_any_element())
}

fn markers_list(doc: &Entity<Document>, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let colors = WaveColors::new(cx);
    let d = doc.read(cx);
    let tf = d.view_time_format();
    let cursor = d.cursor;
    let markers = d.markers.clone();
    let mut list = v_flex().w(px(320.)).gap_0p5();
    if markers.is_empty() {
        list = list.child(
            div()
                .p_2()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child("No markers. Press M to drop one at the cursor."),
        );
    }
    for m in markers {
        let delta = cursor.map(|c| {
            if m.time == c {
                "at cursor".to_string()
            } else {
                tf.format_delta(m.time as i128 - c as i128)
            }
        });
        let id = m.id;
        let jump_doc = doc.clone();
        let rename_doc = doc.clone();
        let remove_doc = doc.clone();
        let name = m.name.clone();
        list = list.child(
            h_flex()
                .id(("marker", id))
                .px_2()
                .py_1()
                .gap_2()
                .items_center()
                .rounded(theme.radius)
                .cursor_pointer()
                .hover(|s| s.bg(theme.list_hover))
                .on_click(move |_, _, cx| {
                    jump_doc.update(cx, |d, cx| {
                        d.move_cursor_to(m.time);
                        cx.notify();
                    });
                })
                .child(div().flex_none().size(px(8.)).rounded_full().bg(colors.marker))
                .child(div().flex_1().min_w_0().truncate().text_sm().child(m.name.clone()))
                .child(
                    div()
                        .flex_none()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .child(tf.format(m.time)),
                )
                .child(
                    div()
                        .flex_none()
                        .w(px(84.))
                        .text_right()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(delta.unwrap_or_default()),
                )
                .child(
                    Button::new(("rename-marker", id))
                        .ghost()
                        .xsmall()
                        .icon(Icon::Pencil)
                        .accessibility_label(format!("Rename marker {}", m.name))
                        .tooltip("Rename")
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            rename_marker(rename_doc.clone(), id, name.clone(), window, cx);
                        }),
                )
                .child(
                    Button::new(("remove-marker", id))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .accessibility_label(format!("Remove marker {}", m.name))
                        .tooltip("Remove")
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            remove_doc.update(cx, |d, cx| {
                                d.remove_marker(id);
                                cx.notify();
                            });
                        }),
                ),
        );
    }
    let clear_doc = doc.clone();
    let has_markers = !doc.read(cx).markers.is_empty();
    v_flex().gap_2().child(list).child(
        h_flex()
            .gap_2()
            .justify_end()
            .child(
                Button::new("add-marker")
                    .small()
                    .icon(Icon::Flag)
                    .label("Add at Cursor")
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(AddMarker), cx)),
            )
            .when(has_markers, |row| {
                row.child(
                    Button::new("clear-markers")
                        .small()
                        .ghost()
                        .label("Remove All")
                        .on_click(move |_, _, cx| {
                            clear_doc.update(cx, |d, cx| {
                                d.clear_markers();
                                cx.notify();
                            });
                        }),
                )
            }),
    )
}

fn rename_marker(doc: Entity<Document>, id: u32, current: SharedString, window: &mut Window, cx: &mut App) {
    let input = cx.new(|cx| InputState::new(window, cx).default_value(current));
    input.update(cx, |i, cx| {
        i.focus(window, cx);
        i.select_all(window, cx);
    });
    window.open_dialog(cx, move |dialog, _, _| {
        let input = input.clone();
        let doc = doc.clone();
        dialog
            .title("Rename Marker")
            .width(px(360.))
            .child(Input::new(&input))
            .on_ok(move |_, _, cx| {
                let name = input.read(cx).value().trim().to_string();
                if !name.is_empty() {
                    doc.update(cx, |d, cx| {
                        d.rename_marker(id, name.into());
                        cx.notify();
                    });
                }
                true
            })
    });
}
