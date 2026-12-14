//! The Controls window: every shortcut and mouse gesture. The keys are
//! read from the keymap, so the list always matches this build and platform.

use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, TitleBar, h_flex, v_flex};
use gpui_kit::*;

use crate::actions::*;

/// The open Controls window, so a second request brings it forward.
struct ControlsWindow(AnyWindowHandle);

impl Global for ControlsWindow {}

pub fn open(cx: &mut App) {
    if let Some(handle) = cx.try_global::<ControlsWindow>().map(|w| w.0)
        && cx.windows().iter().any(|w| w.window_id() == handle.window_id())
    {
        // Deferred, as in the About window: from this window's own keys the
        // window is busy dispatching the action.
        cx.defer(move |cx| {
            handle.update(cx, |_, window, _| window.activate_window()).ok();
        });
        return;
    }
    let mut options = TitleBar::window_options();
    options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
        None,
        size(px(640.), px(680.)),
        cx,
    )));
    options.window_min_size = Some(size(px(480.), px(320.)));
    options.is_minimizable = false;
    let opening = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| ControlsView::new(window, cx)));
    cx.spawn(async move |cx| match opening.await {
        Ok((handle, view)) => cx.update(|cx| {
            cx.set_global(ControlsWindow(handle));
            handle
                .update(cx, |_, window, cx| {
                    window.set_window_title("Controls");
                    view.read(cx).focus.clone().focus(window, cx);
                })
                .ok();
        }),
        Err(e) => log::error!("could not open the Controls window: {e:#}"),
    })
    .detach();
}

/// Where a key binding works, from its key context.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Scope {
    /// Anywhere in the main window.
    Everywhere,
    /// The waveform area.
    Waves,
    /// The signal browser.
    Tree,
}

impl Scope {
    /// The scope of `binding`, or `None` for one that works only in another
    /// window, such as Settings.
    fn of(binding: &KeyBinding) -> Option<Scope> {
        let Some(predicate) = binding.predicate() else {
            return Some(Scope::Everywhere);
        };
        [
            (WORKSPACE_CONTEXT, Scope::Everywhere),
            (WAVES_CONTEXT, Scope::Waves),
            (HIERARCHY_CONTEXT, Scope::Tree),
        ]
        .into_iter()
        .find(|(context, _)| KeyContext::parse(context).is_ok_and(|c| predicate.eval(&[c])))
        .map(|(_, scope)| scope)
    }
}

/// A piece of a mouse gesture: words, or a modifier key drawn as a key.
#[derive(Clone, Copy)]
enum Part {
    Text(&'static str),
    Shift,
    Alt,
    /// Cmd on macOS, Ctrl elsewhere.
    Primary,
}

enum Keys {
    /// Every binding of these actions in the section's scopes, in keymap order.
    Actions(Vec<Box<dyn Action>>),
    /// Mouse gestures that do the same thing.
    Gestures(&'static [&'static [Part]]),
}

struct Row {
    keys: Keys,
    does: &'static str,
}

impl Row {
    #[cfg(test)]
    fn lists(&self, action: &dyn Action) -> bool {
        matches!(&self.keys, Keys::Actions(actions) if actions.iter().any(|a| a.partial_eq(action)))
    }
}

fn keys(actions: &[&dyn Action], does: &'static str) -> Row {
    Row {
        keys: Keys::Actions(actions.iter().map(|a| a.boxed_clone()).collect()),
        does,
    }
}

fn mouse(gestures: &'static [&'static [Part]], does: &'static str) -> Row {
    Row {
        keys: Keys::Gestures(gestures),
        does,
    }
}

struct Section {
    title: &'static str,
    intro: Option<&'static str>,
    /// Where the key rows look for bindings.
    scopes: &'static [Scope],
    rows: Vec<Row>,
}

fn sections() -> Vec<Section> {
    use Part::*;
    vec![
        Section {
            title: "Waveform area",
            intro: Some("The ruler and the waves under it, with the signal names and values to their left."),
            scopes: &[Scope::Waves],
            rows: vec![
                mouse(&[&[Text("Click or drag in the waves")]], "Place the cursor"),
                mouse(
                    &[&[Shift, Text("click")]],
                    "Move the baseline there. On the baseline, remove it",
                ),
                mouse(
                    &[&[Text("Drag across the ruler")]],
                    "Zoom to the time range dragged over",
                ),
                mouse(&[&[Text("Drag a marker or the baseline on the ruler")]], "Move it"),
                mouse(&[&[Text("Scroll up or down")]], "Scroll the rows"),
                mouse(
                    &[
                        &[Text("Scroll sideways")],
                        &[Shift, Text("scroll")],
                        &[Text("Middle-drag")],
                    ],
                    "Pan through time",
                ),
                mouse(
                    &[&[Primary, Text("scroll")], &[Text("Pinch")]],
                    "Zoom around the pointer",
                ),
                keys(&[&ZoomIn], "Zoom in, around the cursor when it is on screen"),
                keys(&[&ZoomOut], "Zoom out"),
                keys(&[&ZoomFit], "Zoom to fit the whole file"),
                keys(&[&AddMarker], "Add a marker at the cursor"),
                keys(&[&ShowMarkers], "Show the list of markers"),
                keys(&[&SetBaseline], "Set the baseline at the cursor"),
                keys(&[&ClearBaseline], "Clear the baseline"),
                keys(&[&FocusSearch], "Jump to the signal search"),
            ],
        },
        Section {
            title: "Signal names",
            intro: Some("The rows' names and values, left of the waves."),
            scopes: &[Scope::Waves],
            rows: vec![
                mouse(&[&[Text("Click")]], "Select the row"),
                mouse(&[&[Shift, Text("click")]], "Select every row from the last one clicked"),
                mouse(
                    &[&[Primary, Text("click")]],
                    "Add the row to the selection, or take it out",
                ),
                mouse(&[&[Text("Drag")]], "Move the selected rows, into a group or out of one"),
                mouse(&[&[Text("Double-click a group")]], "Collapse or expand it"),
                mouse(
                    &[&[Text("Right-click")]],
                    "Open the row's menu: rename, group, formats, bits, time shift, decoders",
                ),
                mouse(
                    &[&[Text("Drag the line between two columns")]],
                    "Make the names or values column wider or narrower",
                ),
                keys(&[&SelectPrevRow, &SelectNextRow], "Select the row above or below"),
                keys(&[&ExtendPrevRow, &ExtendNextRow], "Extend the selection up or down"),
                keys(&[&MoveRowsUp, &MoveRowsDown], "Move the selected rows up or down"),
                keys(&[&SelectAllRows], "Select every row"),
                keys(
                    &[&RemoveSelectedBackward],
                    "Remove the selected rows and select the row above",
                ),
                keys(&[&RemoveSelected], "Remove the selected rows and select the row below"),
                keys(&[&GroupSelected], "Group the selected rows"),
                keys(&[&Ungroup], "Ungroup the selected groups"),
            ],
        },
        Section {
            title: "Moving the cursor",
            intro: Some("In the waveform area, through the selected rows, or all rows when none are selected."),
            scopes: &[Scope::Waves, Scope::Everywhere],
            rows: vec![
                keys(&[&PrevEdge, &NextEdge], "Go to the previous or next change"),
                keys(
                    &[&PrevRisingEdge, &NextRisingEdge],
                    "Go to the previous or next rising edge",
                ),
                keys(
                    &[&PrevFallingEdge, &NextFallingEdge],
                    "Go to the previous or next falling edge",
                ),
                keys(&[&FindValue], "Find the next time the selected row has a value"),
                keys(&[&FindNextValue], "Go to the next match of the last value searched for"),
                keys(&[&FindPrevValue], "Go to the previous match"),
                keys(&[&GoToTime], "Go to a time"),
                keys(&[&PrevMarker, &NextMarker], "Go to the previous or next marker"),
                keys(&[&CursorStart, &CursorEnd], "Go to the start or end of the file"),
            ],
        },
        Section {
            title: "Signal browser",
            intro: Some("The tree of scopes and signals on the left."),
            scopes: &[Scope::Tree],
            rows: vec![
                mouse(&[&[Text("Double-click a signal")]], "Add it to the waves"),
                mouse(
                    &[&[Text("Click")], &[Shift, Text("click")], &[Primary, Text("click")]],
                    "Pick one signal, a run of them, or one more",
                ),
                mouse(&[&[Text("Click a scope")]], "Open or close it"),
                mouse(
                    &[&[Alt, Text("double-click a scope")]],
                    "Add its signals as a group, without opening it",
                ),
                mouse(
                    &[&[Text("Drag signals or a scope into the waves")]],
                    "Add them where dropped. A scope comes in as a group",
                ),
                mouse(
                    &[&[Text("Right-click")]],
                    "Add the signals or a scope, with or without its subscopes, or copy the path",
                ),
                mouse(&[&[Text("Double-click or drag a decoder")]], "Add it to the waves"),
                keys(&[&TreeUp, &TreeDown], "Move through the tree"),
                keys(&[&TreeCollapse, &TreeExpand], "Close or open a scope"),
                keys(
                    &[&AddSelectedSignals],
                    "Add the picked signals, or a scope's own signals as a group",
                ),
                keys(
                    &[&AddSelectedRecursive],
                    "Add a scope with its subscopes, each as a group inside the last",
                ),
                keys(&[&FocusWaves], "Go back to the waves"),
            ],
        },
        Section {
            title: "Everywhere",
            intro: None,
            scopes: &[Scope::Everywhere],
            rows: vec![
                keys(&[&NewWindow], "Open a new window"),
                keys(&[&Open], "Open a file. Dropping one on the window opens it too"),
                keys(&[&Reload], "Reload the file"),
                keys(&[&SaveView], "Save the view as a .weft file"),
                keys(&[&SaveViewAs], "Save the view under a new name"),
                keys(&[&CloseWindow], "Close the window"),
                keys(&[&Undo], "Undo a change to the view"),
                keys(&[&Redo], "Redo it"),
                keys(&[&FocusSearch], "Jump to the signal search"),
                keys(&[&ZoomIn, &ZoomOut], "Zoom in or out"),
                keys(&[&ZoomFit], "Zoom to fit the whole file"),
                keys(&[&ToggleSidebar], "Show or hide the signal browser"),
                keys(&[&OpenPreferences], "Open the settings"),
                keys(&[&Hide], "Hide Weft"),
                keys(&[&HideOthers], "Hide the other apps"),
                keys(&[&Minimize], "Minimize the window"),
                keys(&[&Quit], "Quit"),
            ],
        },
    ]
}

/// What a row shows on its left: key caps and the words between them. Each
/// word is a piece of its own, so a long gesture wraps between words.
enum Piece {
    Key(SharedString),
    Word(&'static str),
    /// Between two gestures that do the same thing, drawn muted.
    Or,
}

struct ShownRow {
    pieces: Vec<Piece>,
    does: &'static str,
}

struct ShownSection {
    title: &'static str,
    intro: Option<&'static str>,
    rows: Vec<ShownRow>,
}

/// How a key shows on its cap. On macOS the kit draws both Backspace and
/// Delete as the backspace symbol, so Delete gets the forward delete one, and
/// Escape gets the word on the key instead of its little used symbol.
fn key_label(key: &KeybindingKeystroke) -> SharedString {
    let stroke = Keystroke {
        modifiers: *key.modifiers(),
        key: key.key().into(),
        key_char: None,
    };
    let text = Kbd::format(&stroke);
    if !cfg!(target_os = "macos") {
        return text.into();
    }
    match key.key() {
        "delete" => text.replace('\u{232b}', "\u{2326}").into(),
        "escape" => text.replace('\u{238b}', "esc").into(),
        _ => text.into(),
    }
}

fn modifier_label(part: Part) -> Option<SharedString> {
    let key = match part {
        Part::Text(_) => return None,
        Part::Shift => "shift",
        Part::Alt => "alt",
        Part::Primary if cfg!(target_os = "macos") => "cmd",
        Part::Primary => "ctrl",
    };
    Some(
        Kbd::format(&Keystroke {
            modifiers: Modifiers::default(),
            key: key.into(),
            key_char: None,
        })
        .into(),
    )
}

/// The sections with their keys looked up. Rows of actions that have no key
/// on this platform are left out.
fn shown(keymap: &Keymap) -> Vec<ShownSection> {
    sections()
        .into_iter()
        .map(|section| {
            let rows = section
                .rows
                .into_iter()
                .filter_map(|row| {
                    let pieces = match &row.keys {
                        Keys::Actions(actions) => actions
                            .iter()
                            .flat_map(|action| keymap.bindings_for_action(action.as_ref()))
                            .filter(|b| Scope::of(b).is_some_and(|s| section.scopes.contains(&s)))
                            .filter_map(|b| b.keystrokes().first().map(key_label))
                            .map(Piece::Key)
                            .collect::<Vec<_>>(),
                        Keys::Gestures(gestures) => {
                            let mut pieces = Vec::new();
                            for (i, gesture) in gestures.iter().enumerate() {
                                if i > 0 {
                                    pieces.push(Piece::Or);
                                }
                                for part in gesture.iter() {
                                    match (part, modifier_label(*part)) {
                                        (Part::Text(text), _) => {
                                            pieces.extend(text.split_whitespace().map(Piece::Word))
                                        }
                                        (_, Some(label)) => pieces.push(Piece::Key(label)),
                                        (_, None) => {}
                                    }
                                }
                            }
                            pieces
                        }
                    };
                    (!pieces.is_empty()).then_some(ShownRow { pieces, does: row.does })
                })
                .collect();
            ShownSection {
                title: section.title,
                intro: section.intro,
                rows,
            }
        })
        .collect()
}

struct ControlsView {
    focus: FocusHandle,
    sections: Vec<ShownSection>,
}

impl ControlsView {
    fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        let sections = shown(&cx.key_bindings().borrow());
        Self {
            focus: cx.focus_handle(),
            sections,
        }
    }
}

impl Render for ControlsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let border = theme.border;
        let sections = self.sections.iter().map(|section| {
            v_flex()
                .gap_1()
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(section.title))
                .children(
                    section
                        .intro
                        .map(|intro| div().text_xs().text_color(muted).child(intro)),
                )
                .child(v_flex().mt_1().children(section.rows.iter().map(|row| {
                    h_flex()
                        .items_start()
                        .gap_4()
                        .py_1()
                        .border_b_1()
                        .border_color(border)
                        .child(
                            h_flex()
                                .w(px(240.))
                                .flex_none()
                                .flex_wrap()
                                .items_center()
                                .gap_1()
                                .text_sm()
                                .children(row.pieces.iter().map(|piece| match piece {
                                    Piece::Key(label) => Kbd::label(label.clone()).outline().into_any_element(),
                                    Piece::Word(word) => div().child(*word).into_any_element(),
                                    Piece::Or => div().text_color(muted).child("or").into_any_element(),
                                })),
                        )
                        .child(div().flex_1().min_w_0().text_sm().child(row.does))
                })))
        });
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .key_context(CONTROLS_CONTEXT)
            .track_focus(&self.focus)
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .child(
                TitleBar::new().bg(theme.title_bar).child(
                    div()
                        .flex_1()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("Controls"),
                ),
            )
            .child(
                div().flex_1().min_h_0().child(
                    v_flex()
                        .id("controls")
                        .size_full()
                        .overflow_y_scrollbar()
                        .px_6()
                        .py_4()
                        .gap_6()
                        .children(sections),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;

    use super::{Piece, Scope, sections, shown};
    use crate::actions::bind_keys;

    /// A new binding has to be listed, or the window would leave it out.
    #[gpui_kit::test]
    fn every_binding_is_listed(cx: &mut TestAppContext) {
        cx.update(|cx| {
            bind_keys(cx);
            let sections = sections();
            for binding in cx.key_bindings().borrow().bindings() {
                let Some(scope) = Scope::of(binding) else {
                    continue;
                };
                let listed = sections
                    .iter()
                    .filter(|s| s.scopes.contains(&scope))
                    .any(|s| s.rows.iter().any(|r| r.lists(binding.action())));
                assert!(
                    listed,
                    "{} ({scope:?}) is bound but not listed",
                    binding.action().name()
                );
            }
        });
    }

    #[gpui_kit::test]
    fn rows_show_their_keys(cx: &mut TestAppContext) {
        cx.update(|cx| {
            bind_keys(cx);
            let sections = shown(&cx.key_bindings().borrow());
            let keys = |title: &str, does: &str| -> Vec<String> {
                let section = sections.iter().find(|s| s.title == title).unwrap();
                let row = section.rows.iter().find(|r| r.does == does).unwrap();
                row.pieces
                    .iter()
                    .filter_map(|p| match p {
                        Piece::Key(k) => Some(k.to_string()),
                        Piece::Word(_) | Piece::Or => None,
                    })
                    .collect()
            };
            // The waves' own keys, without the window-wide ones.
            assert_eq!(keys("Waveform area", "Zoom out"), ["-"]);
            // Both scopes, the waves' key first.
            assert_eq!(
                keys(
                    "Moving the cursor",
                    "Go to the next match of the last value searched for"
                )
                .len(),
                2
            );
            if cfg!(target_os = "macos") {
                assert_eq!(keys("Everywhere", "Redo it"), ["\u{21e7}\u{2318}Z"]);
                assert_eq!(
                    keys("Signal names", "Remove the selected rows and select the row below"),
                    ["\u{2326}"]
                );
            } else {
                assert_eq!(keys("Everywhere", "Redo it"), ["Ctrl+Shift+Z", "Ctrl+Y"]);
            }
        });
    }
}
