//! The dialogs that ask for a time or a value: Go to Time, Find Value and
//! Time Shift.

use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use weft_core::Radix;

use crate::document::{Document, RowId, SeekStop, SignalRow, Sought, ValueSearch};
use crate::ui::wave_view::focus_field;

/// Marks the toast of a search that found nothing, so a new one replaces
/// the last instead of piling up while a key repeats.
pub struct SeekToast;

/// Says that a search found nothing, once it ends.
pub fn report(task: Task<Sought>, window: &mut Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            if let Sought::Missing(message) = task.await {
                cx.update(|window, cx| {
                    let toast = Notification::info(message).id::<SeekToast>().autohide(true);
                    window.push_notification(toast, cx);
                })
                .ok();
            }
        })
        .detach();
}

/// Asks for a time and puts the cursor there, see
/// [`Document::time_from_text`].
pub fn go_to_time(doc: Entity<Document>, window: &mut Window, cx: &mut App) {
    // Opened from a menu, see `filter_dialog::open`.
    window.defer(cx, move |window, cx| show_go_to_time(doc, window, cx));
}

fn show_go_to_time(doc: Entity<Document>, window: &mut Window, cx: &mut App) {
    let d = doc.read(cx);
    let tf = d.time_format();
    let span = d.span();
    let current = d.cursor.map(|t| tf.format(t)).unwrap_or_default();
    let hint = format!(
        "A time with a unit, like 1.5us, a tick count, a marker's name, or +10ns or -10ns from the \
         cursor. The file runs from {} to {}.",
        tf.format(span.start),
        tf.format(span.end)
    );
    let input = cx.new(|cx| InputState::new(window, cx).placeholder("1.5us").default_value(current));
    let field = cx.new(|cx| Field::new(input.clone(), hint, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        let (doc, field) = (doc.clone(), field.clone());
        dialog
            .title("Go to Time")
            .width(px(400.))
            .child(field.clone())
            .on_ok(move |_, _, cx| go(&doc, &field, cx))
    });
    focus_field(&input, window, cx);
}

/// Moves the cursor to the typed time. False, with the field saying why,
/// when the text is no time or the time is not in the file.
fn go(doc: &Entity<Document>, field: &Entity<Field>, cx: &mut App) -> bool {
    let text = field.read(cx).input.read(cx).value().to_string();
    let moved = doc.update(cx, |d, cx| {
        let t = d.time_from_text(&text)?;
        d.move_cursor_to(t);
        cx.notify();
        Ok::<_, String>(())
    });
    match moved {
        Ok(()) => true,
        Err(e) => {
            field.update(cx, |f, cx| {
                f.error = Some(e.into());
                cx.notify();
            });
            false
        }
    }
}

/// Asks how far to shift the signal rows an edit of `row` reaches, or the
/// selected ones without a row, see [`Document::shift_targets`].
pub fn time_shift(doc: Entity<Document>, row: Option<RowId>, window: &mut Window, cx: &mut App) {
    window.defer(cx, move |window, cx| show_time_shift(doc, row, window, cx));
}

fn show_time_shift(doc: Entity<Document>, row: Option<RowId>, window: &mut Window, cx: &mut App) {
    let d = doc.read(cx);
    let ids = d.shift_targets(row);
    let rows: Vec<_> = ids
        .iter()
        .filter_map(|&id| d.index_of(id))
        .map(|ix| &d.rows[ix])
        .collect();
    let Some(first) = rows.first() else {
        let toast = Notification::info("Select the signals to shift first.")
            .id::<SeekToast>()
            .autohide(true);
        window.push_notification(toast, cx);
        return;
    };
    let shifts: Vec<i64> = rows.iter().filter_map(|r| Some(r.as_signal()?.shift)).collect();
    let same = shifts.iter().all(|&s| s == shifts[0]);
    let current = match shifts[0] {
        s if same && s != 0 => d.shift_text(s).replace(' ', ""),
        _ => String::new(),
    };
    let (title, they): (SharedString, _) = match rows.len() {
        1 => (
            format!("Time Shift of {}", first.label()).into(),
            "the row shows its values",
        ),
        n => (format!("Time Shift of {n} Rows").into(), "the rows show their values"),
    };
    let hint = format!("How much later {they}, like 10ns, or earlier, like -10ns. 0 takes the shift away.");
    let input = cx.new(|cx| InputState::new(window, cx).placeholder("10ns").default_value(current));
    let field = cx.new(|cx| Field::new(input.clone(), hint, cx));
    let ids: Rc<[RowId]> = ids.into();
    window.open_dialog(cx, move |dialog, _, _| {
        let (doc, field, ids) = (doc.clone(), field.clone(), ids.clone());
        dialog
            .title(title.clone())
            .width(px(400.))
            .child(field.clone())
            .on_ok(move |_, _, cx| shift(&doc, &field, &ids, cx))
    });
    focus_field(&input, window, cx);
}

/// Shifts the rows by the typed time. False, with the field saying why,
/// when the text is no time.
fn shift(doc: &Entity<Document>, field: &Entity<Field>, ids: &[RowId], cx: &mut App) -> bool {
    let text = field.read(cx).input.read(cx).value().to_string();
    // An empty field takes the shift away, as 0 does.
    let text = if text.trim().is_empty() { "0" } else { text.as_str() };
    let shifted = doc.update(cx, |d, cx| {
        let shift = d.shift_from_text(text)?;
        d.set_shift(ids, shift);
        cx.notify();
        Ok::<_, String>(())
    });
    match shifted {
        Ok(()) => true,
        Err(e) => {
            field.update(cx, |f, cx| {
                f.error = Some(e.into());
                cx.notify();
            });
            false
        }
    }
}

/// Asks which bits of a bus to show in a row of their own, for the bus in
/// row `row` or else the selected one.
pub fn slice_bus(doc: Entity<Document>, row: Option<RowId>, window: &mut Window, cx: &mut App) {
    window.defer(cx, move |window, cx| show_slice_bus(doc, row, window, cx));
}

fn show_slice_bus(doc: Entity<Document>, row: Option<RowId>, window: &mut Window, cx: &mut App) {
    let d = doc.read(cx);
    let bus = match row {
        Some(id) => d.index_of(id).map(|ix| &d.rows[ix]),
        None => d.value_search_row(),
    };
    let bus = bus.filter(|r| d.index_of(r.id).is_some_and(|ix| d.can_expand(ix)));
    let Some((bus, var)) = bus.and_then(|r| Some((r, r.as_signal()?.var?))) else {
        let toast = Notification::info("Select a bus to slice first.")
            .id::<SeekToast>()
            .autohide(true);
        window.push_notification(toast, cx);
        return;
    };
    let (id, title) = (bus.id, SharedString::from(format!("Slice of {}", bus.label())));
    let v = d.wave.hierarchy.var(var);
    // The left half of the bus, 7:4 of [7:0] or 0:3 of [0:7].
    let example = match v.range {
        Some((left, right)) if left > right => format!("{left}:{}", (left + right + 1).div_euclid(2)),
        Some((left, right)) => format!("{left}:{}", (left + right).div_euclid(2)),
        None => "7:4".into(),
    };
    let hint = format!("The bits to show in a row of their own, like {example}, or one bit.");
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(example));
    let field = cx.new(|cx| Field::new(input.clone(), hint, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        let (doc, field) = (doc.clone(), field.clone());
        dialog
            .title(title.clone())
            .width(px(400.))
            .child(field.clone())
            .on_ok(move |_, _, cx| slice(&doc, &field, id, cx))
    });
    focus_field(&input, window, cx);
}

/// Adds the typed slice. False, with the field saying why, when it names
/// no bits of the bus.
fn slice(doc: &Entity<Document>, field: &Entity<Field>, id: RowId, cx: &mut App) -> bool {
    let text = field.read(cx).input.read(cx).value().to_string();
    match doc.update(cx, |d, cx| d.add_slice(id, &text, cx)) {
        Ok(_) => true,
        Err(e) => {
            field.update(cx, |f, cx| {
                f.error = Some(e.into());
                cx.notify();
            });
            false
        }
    }
}

/// Asks for a value of the selected row and moves the cursor to the next
/// or previous time the row takes it.
pub fn find_value(doc: Entity<Document>, window: &mut Window, cx: &mut App) {
    window.defer(cx, move |window, cx| show_find_value(doc, window, cx));
}

fn show_find_value(doc: Entity<Document>, window: &mut Window, cx: &mut App) {
    let d = doc.read(cx);
    let Some((row, s)) = d.value_search_row().and_then(|r| Some((r, r.as_signal()?))) else {
        let toast = Notification::info("Select the signal to search in first.")
            .id::<SeekToast>()
            .autohide(true);
        window.push_notification(toast, cx);
        return;
    };
    let (id, label, hint) = (row.id, row.label(), value_hint(s));
    // The last value searched for in this row, to search again or change,
    // or else the value at the cursor, to find where it comes again.
    let last = d.value_search.as_ref().filter(|s| s.row == id).map(|s| s.text.clone());
    let text = last.or_else(|| d.text_at_cursor(row)).unwrap_or_default();
    let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
    let field = cx.new(|cx| Field::new(input.clone(), hint, cx));
    let search = {
        let field = field.clone();
        Rc::new(move |forward: bool, window: &mut Window, cx: &mut App| {
            let text = field.read(cx).input.read(cx).value().to_string();
            let task = doc.update(cx, |d, cx| d.find_value(ValueSearch { row: id, text }, forward, cx));
            // Closing the dialog drops the field and so stops the search.
            let stop = doc.read(cx).seek_stop();
            let search = field.update(cx, |f, cx| {
                f.searches += 1;
                f.busy = true;
                f.error = None;
                f.stop = stop;
                cx.notify();
                f.searches
            });
            let field = field.downgrade();
            window
                .spawn(cx, async move |cx| {
                    let sought = task.await;
                    cx.update(|window, cx| {
                        let Some(field) = field.upgrade() else {
                            return;
                        };
                        field.update(cx, |f, cx| {
                            // A later search says how it went itself.
                            if f.searches != search {
                                return;
                            }
                            f.busy = false;
                            f.stop = None;
                            if let Sought::Missing(message) = &sought {
                                f.error = Some(message.clone().into());
                            }
                            cx.notify();
                        });
                        if let Sought::Moved(_) = sought {
                            window.close_dialog(cx);
                        }
                    })
                    .ok();
                })
                .detach();
        })
    };
    let title: SharedString = format!("Find Value in {label}").into();
    window.open_dialog(cx, move |dialog, _, _| {
        let (on_enter, on_prev, on_next) = (search.clone(), search.clone(), search.clone());
        // The buttons act themselves rather than through the dialog, so a
        // press from VoiceOver works as a click does.
        let prev = Button::new("find-prev")
            .label("Previous")
            .on_click(move |_, window, cx| on_prev(false, window, cx));
        let next = Button::new("find-next")
            .primary()
            .label("Next")
            .on_click(move |_, window, cx| on_next(true, window, cx));
        let cancel = Button::new("find-cancel")
            .label("Cancel")
            .on_click(|_, window, cx| window.close_dialog(cx));
        dialog
            .title(title.clone())
            .width(px(440.))
            .child(field.clone())
            .footer(DialogFooter::new().child(cancel).child(prev).child(next))
            .on_ok(move |_, window, cx| {
                // The search closes it once it finds the value.
                on_enter(true, window, cx);
                false
            })
    });
    focus_field(&input, window, cx);
}

/// What a value of the row may be typed as.
fn value_hint(s: &SignalRow) -> String {
    let Some(width) = s.width() else {
        return "The value as the row shows it. * stands for any text and ? for any character.".into();
    };
    let format = &s.format;
    let fixed = format.frac_bits_for(width) > 0;
    let how = match format.radix {
        _ if fixed => "A fixed point number".to_string(),
        Radix::Float if matches!(width, 16 | 32 | 64) => "A number".to_string(),
        Radix::Float => "Hexadecimal".to_string(),
        Radix::Time => "A time, like 1.5us,".to_string(),
        Radix::Ascii => "Text".to_string(),
        r => r.label().to_string(),
    };
    let mut hint = how;
    let mut named = format.radix == Radix::Ascii;
    if format.shows_names(width) {
        if let Some(names) = &s.names.0 {
            hint.push_str(&format!(" or a name from {}", names.name()));
            named = true;
        } else if s.enum_map.is_some() && format.radix != Radix::Bin {
            hint.push_str(" or an enum name");
            named = true;
        }
    }
    hint.push_str(", as the row shows it.");
    let float = format.radix == Radix::Float && matches!(width, 16 | 32 | 64);
    if !fixed && !float && matches!(format.radix, Radix::Bin | Radix::Hex | Radix::Oct | Radix::Float) {
        hint.push_str(" ? stands for any digit.");
    }
    if named {
        hint.push_str(" In text * stands for any run of characters.");
    }
    if format.radix != Radix::Ascii {
        hint.push_str(" x finds unknown values, z high impedance.");
    }
    hint
}

/// A field with a hint below it, which an error or the search's progress
/// takes the place of.
struct Field {
    input: Entity<InputState>,
    hint: SharedString,
    error: Option<SharedString>,
    busy: bool,
    /// How many searches the field started, so only the last one's
    /// result shows.
    searches: u64,
    /// Stops the search the field waits for when the field goes.
    stop: Option<SeekStop>,
    _change: Subscription,
}

impl Field {
    fn new(input: Entity<InputState>, hint: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        let change = cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) && this.error.take().is_some() {
                cx.notify();
            }
        });
        Self {
            input,
            hint: hint.into(),
            error: None,
            busy: false,
            searches: 0,
            stop: None,
            _change: change,
        }
    }
}

impl Render for Field {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (text, color): (SharedString, _) = match (&self.error, self.busy) {
            (Some(e), _) => (e.clone(), theme.danger),
            (None, true) => ("Searching...".into(), theme.muted_foreground),
            (None, false) => (self.hint.clone(), theme.muted_foreground),
        };
        v_flex()
            .gap_2()
            .child(Input::new(&self.input))
            .child(div().text_xs().text_color(color).child(text))
    }
}
