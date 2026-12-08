//! The dialog that loads a value filter or changes one: the command that
//! runs it, the signals it names on its own, how it gets values and the
//! name it goes by.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use weft_core::control::path_matches;
use weft_core::filter::{find_program, split_command};
use weft_core::mapping::split_globs;
use weft_core::view_file::command_line_in;
use weft_core::{FilterRadix, FilterSpec};

use crate::ui::wave_view::focus_field;

/// What a filter is loaded for.
pub struct Target {
    /// Where relative paths in the command lead: the waveform's folder.
    pub base: PathBuf,
    /// The paths of the shown buses on Automatic, which the filter's
    /// signals may take in.
    pub buses: Vec<String>,
    /// Whether the filter has to name its signals, as no rows are selected
    /// for it.
    pub needs_signals: bool,
}

/// Asks for a filter's command, signals, input and name, starting from
/// `editing` when there is one. `done` gets the filter once it names a
/// program that can run.
pub fn open(
    editing: Option<FilterSpec>,
    target: Target,
    done: impl FnOnce(FilterSpec, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    // A dialog gives focus back to what had it when it opened. Opened from a
    // menu, that would be the menu, which is gone by then, and the window
    // would stop hearing keys. Once the menu is closed, the view has it.
    window.defer(cx, move |window, cx| show(editing.as_ref(), target, done, window, cx));
}

fn show(
    editing: Option<&FilterSpec>,
    target: Target,
    done: impl FnOnce(FilterSpec, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let form = cx.new(|cx| FilterForm::new(editing, target, window, cx));
    let command = form.read(cx).command.clone();
    let (title, ok) = match editing {
        Some(_) => ("Edit Value Filter", "Save"),
        None => ("Load Value Filter", "Load"),
    };
    // The dialog may build itself again, the filter goes out once.
    let done = Rc::new(RefCell::new(Some(done)));
    // Closes the dialog once the command names a program, which is looked
    // up off the UI thread, or points at what is wrong.
    let weak = form.downgrade();
    let submit = Rc::new(move |window: &mut Window, cx: &mut App| {
        let Ok(resolve) = weak.update(cx, |f, cx| f.resolve(cx)) else {
            return;
        };
        let (weak, done) = (weak.clone(), done.clone());
        window
            .spawn(cx, async move |cx| {
                let resolved = resolve.await;
                cx.update(|window, cx| {
                    // Gone with the dialog, as after Cancel.
                    let Some(form) = weak.upgrade() else {
                        return;
                    };
                    match resolved {
                        Ok(spec) => {
                            if let Some(done) = done.borrow_mut().take() {
                                window.close_dialog(cx);
                                done(spec, cx);
                            }
                        }
                        Err((field, error)) => form.update(cx, |f, cx| {
                            f.error = Some((field, error.into()));
                            cx.notify();
                        }),
                    }
                })
                .ok();
            })
            .detach();
    });
    window.open_dialog(cx, move |dialog, _, _| {
        let (on_enter, on_press) = (submit.clone(), submit.clone());
        // The buttons act themselves rather than through the dialog, so a
        // press from VoiceOver works as a click does.
        let ok_button = Button::new("filter-ok")
            .primary()
            .label(ok)
            .on_click(move |_, window, cx| on_press(window, cx));
        let cancel_button = Button::new("filter-cancel")
            .label("Cancel")
            .on_click(|_, window, cx| window.close_dialog(cx));
        dialog
            .title(title)
            .width(px(560.))
            .child(form.clone())
            .footer(DialogFooter::new().child(cancel_button).child(ok_button))
            .on_ok(move |_, window, cx| {
                // `submit` closes it once the command is checked.
                on_enter(window, cx);
                false
            })
    });
    focus_field(&command, window, cx);
}

/// A field the dialog can point an error at.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Command,
    Signals,
}

struct FilterForm {
    command: Entity<InputState>,
    signals: Entity<InputState>,
    name: Entity<InputState>,
    radix: FilterRadix,
    target: Target,
    error: Option<(Field, SharedString)>,
    /// Finds the name the filter gets when the field is left empty.
    _default_name: Task<()>,
    _changes: Vec<Subscription>,
}

impl FilterForm {
    fn new(editing: Option<&FilterSpec>, target: Target, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // As the user would write it in the waveform's folder, which the
        // command is read back from.
        let line = editing.map(|e| command_line_in(e, &target.base)).unwrap_or_default();
        // An edited filter has its program found already.
        let default_name = editing
            .map(|s| {
                FilterSpec {
                    name: None,
                    ..s.clone()
                }
                .name()
            })
            .unwrap_or_default();
        let command = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("python3 disasm.py --xlen 32")
                .default_value(line)
        });
        let signals = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("top.cpu.**.instr_q")
                .default_value(editing.map(|s| s.signals.join(", ")).unwrap_or_default())
        });
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(default_name)
                .default_value(editing.and_then(|s| s.name.clone()).unwrap_or_default())
        });
        let changes = vec![
            cx.subscribe_in(&command, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.command_changed(window, cx);
                }
            }),
            // The count of matching buses follows the field.
            cx.subscribe(&signals, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    if this.error.as_ref().is_some_and(|(f, _)| *f == Field::Signals) {
                        this.error = None;
                    }
                    cx.notify();
                }
            }),
        ];
        Self {
            command,
            signals,
            name,
            radix: editing.map(|s| s.radix).unwrap_or_default(),
            target,
            error: None,
            _default_name: Task::ready(()),
            _changes: changes,
        }
    }

    /// The name field shows the name the filter gets when it is left empty,
    /// once typing pauses: finding the program looks through the PATH.
    fn command_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.error.as_ref().is_some_and(|(f, _)| *f == Field::Command) {
            self.error = None;
        }
        let line = self.command.read(cx).value().to_string();
        let base = self.target.base.clone();
        self._default_name = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            let name = cx.background_spawn(async move { default_name(&line, &base) }).await;
            this.update_in(cx, |this, window, cx| {
                this.name.update(cx, |n, cx| n.set_placeholder(name, window, cx));
            })
            .ok();
        });
        cx.notify();
    }

    /// The signals as typed, one glob each.
    fn globs(&self, cx: &App) -> Vec<String> {
        split_globs(&self.signals.read(cx).value())
    }

    /// How many of the shown buses on Automatic the signals take in.
    fn matching_buses(&self, cx: &App) -> usize {
        let globs = self.globs(cx);
        if globs.is_empty() {
            return 0;
        }
        self.target
            .buses
            .iter()
            .filter(|path| globs.iter().any(|g| path_matches(g, path)))
            .count()
    }

    /// Picks the program or script, which takes the place of the command.
    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            // As picked, links and all, see `absolute_path`. Whether it runs
            // on its own is a look at the file.
            let line = cx
                .background_spawn(async move { FilterSpec::for_file(&path).command_line() })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.command.update(cx, |c, cx| {
                    c.set_value(line, window, cx);
                    c.focus(window, cx);
                });
                this.command_changed(window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// The filter as filled in, or the field that is wrong and why. The
    /// program is looked up off the UI thread.
    fn resolve(&self, cx: &App) -> Task<Result<FilterSpec, (Field, String)>> {
        let words = split_command(&self.command.read(cx).value());
        let signals = self.globs(cx);
        let needs_signals = self.target.needs_signals;
        let base = self.target.base.clone();
        let radix = self.radix;
        let name = self.name.read(cx).value().trim().to_string();
        cx.background_spawn(async move {
            if words.is_empty() {
                return Err((
                    Field::Command,
                    "Enter the program that names the values, and its arguments.".into(),
                ));
            }
            let mut spec = FilterSpec::from_command(&words, &base, |n| find_program(n, false))
                .map_err(|e| (Field::Command, sentence(e)))?;
            if signals.is_empty() && needs_signals {
                return Err((
                    Field::Signals,
                    "No rows are selected, so name the signals the filter is for.".into(),
                ));
            }
            spec.signals = signals;
            spec.radix = radix;
            spec.name = (!name.is_empty()).then_some(name);
            Ok(spec)
        })
    }
}

impl Render for FilterForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let label = |text: &'static str| div().text_sm().font_weight(FontWeight::MEDIUM).child(text);
        let hint = |text: &'static str| div().text_xs().text_color(theme.muted_foreground).child(text);
        let error = |field: Field| {
            self.error
                .clone()
                .filter(|(f, _)| *f == field)
                .map(|(_, e)| div().text_xs().text_color(theme.danger).child(e))
        };
        let matching = match (self.globs(cx).is_empty(), self.matching_buses(cx)) {
            (true, _) => None,
            (false, 0) => Some("Matches none of the buses shown yet.".to_string()),
            (false, 1) => Some("Matches 1 of the buses shown.".to_string()),
            (false, n) => Some(format!("Matches {n} of the buses shown.")),
        };
        let this = cx.entity().downgrade();
        let radix = ButtonGroup::new("filter-radix")
            .outline()
            .small()
            .children(FilterRadix::ALL.map(|r| Button::new(r.key()).label(radix_label(r)).selected(r == self.radix)))
            .on_click(move |clicks: &Vec<usize>, _, cx| {
                if let Some(&ix) = clicks.first() {
                    this.update(cx, |f, cx| {
                        f.radix = FilterRadix::ALL[ix];
                        cx.notify();
                    })
                    .ok();
                }
            });
        v_flex()
            .gap_4()
            .child(
                v_flex()
                    .gap_1p5()
                    .child(label("Command"))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(Input::new(&self.command)))
                            .child(
                                Button::new("filter-choose")
                                    .outline()
                                    .label("Choose...")
                                    .on_click(cx.listener(|this, _, window, cx| this.choose(window, cx))),
                            ),
                    )
                    .children(error(Field::Command))
                    .child(hint(
                        "A program and its arguments, quoted where they hold spaces. A script runs \
                         through its interpreter. Relative paths start at the waveform's folder.",
                    )),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(label("Signals"))
                    .child(Input::new(&self.signals))
                    .children(error(Field::Signals))
                    .children(matching.map(|m| div().text_xs().child(m)))
                    .child(hint(
                        "Buses on Automatic whose path matches use the filter. * matches within a name, \
                         ** across scopes, and commas separate several.",
                    )),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(label("Values Sent As"))
                    .child(h_flex().child(radix))
                    .child(hint(
                        "Each value goes to the filter on a line of its own. A GTKWave filter reads them as its row showed them.",
                    )),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(label("Name"))
                    .child(Input::new(&self.name))
                    .child(hint("Shown in menus. Leave it empty to go by the script or program.")),
            )
    }
}

fn radix_label(radix: FilterRadix) -> &'static str {
    match radix {
        FilterRadix::Hex => "Hex",
        FilterRadix::Bin => "Binary",
        FilterRadix::Oct => "Octal",
        FilterRadix::Dec => "Decimal",
        FilterRadix::Signed => "Signed",
    }
}

/// The name a filter for `line` goes by without one of its own.
fn default_name(line: &str, base: &Path) -> String {
    let words = split_command(line);
    let Some((program, args)) = words.split_first() else {
        return String::new();
    };
    // A program that is not there yet still has a name.
    let spec = FilterSpec::from_command(&words, base, |n| find_program(n, false)).unwrap_or_else(|_| {
        let mut spec = FilterSpec::new(program);
        spec.args = args.to_vec();
        spec
    });
    spec.name()
}

/// A message from `FilterSpec::from_command` as a sentence.
fn sentence(message: String) -> String {
    let mut chars = message.chars();
    match chars.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str()),
        None => message,
    }
}
