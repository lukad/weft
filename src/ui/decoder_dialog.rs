//! The dialog that adds a decoder or changes one: its kind, the signals on
//! its inputs, its settings and its name. A decoder program instead gets
//! the command that runs it and a list of named inputs.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use weft_core::derive::{self, DecoderKind, DecoderSpec, ParamKind, ParamValue};
use weft_core::filter::{FilterSpec, find_program, split_command};
use weft_core::view_file::command_line_in;
use weft_core::{Encoding, VarId, Waveform};

use crate::document::ProjectDecoder;

use crate::ui::wave_view::focus_field;

/// Adds the project file's decoder of a name to the view.
pub type AddProject = Rc<dyn Fn(&str, &mut App) -> anyhow::Result<()>>;

/// What a decoder is added to.
pub struct Target {
    /// The signals are checked against its hierarchy as they are typed.
    pub wave: Arc<Waveform>,
    /// The selected signals, which the inputs of a new decoder start from.
    pub selected: Vec<VarId>,
    /// The names the view's other decoders have.
    pub taken: Vec<String>,
    /// The name a new decoder of each kind gets when the field is left
    /// empty, by kind.
    pub free_names: Vec<(&'static str, String)>,
    /// Where a program named by a relative path is looked for: the
    /// waveform's folder.
    pub base: PathBuf,
    /// Why the last run of the decoder being edited failed.
    pub failure: Option<String>,
    /// The project file's decoders, which a new decoder can be instead.
    pub project: Vec<ProjectDecoder>,
    /// Adds one of `project`, by name.
    pub add_project: Option<AddProject>,
    /// The decoder being edited is the project's as the project file has
    /// it, so a change gives the view its own.
    pub from_project: bool,
}

/// Asks for a decoder, starting from `editing` when there is one. `done`
/// gets it once every field checks out. An error it returns shows in the
/// dialog, which then stays open.
pub fn open(
    editing: Option<DecoderSpec>,
    target: Target,
    done: impl Fn(DecoderSpec, &mut App) -> anyhow::Result<()> + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    // Opened from a menu, see `filter_dialog::open`.
    window.defer(cx, move |window, cx| show(editing, target, done, window, cx));
}

fn show(
    editing: Option<DecoderSpec>,
    target: Target,
    done: impl Fn(DecoderSpec, &mut App) -> anyhow::Result<()> + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let (title, ok) = match editing {
        Some(_) => ("Edit Decoder", "Save"),
        None => ("Add Decoder", "Add"),
    };
    let edit = editing.is_some();
    let form = cx.new(|cx| DecoderForm::new(editing, target, window, cx));
    // A decoder is often edited because it failed, so its problem shows
    // right away, with the field at fault focused.
    let first = form.update(cx, |f, cx| {
        if edit && let Err((field, message)) = f.resolve_now(cx) {
            f.error = Some((field, message));
            if let Some(input) = f.field(field) {
                return input.clone();
            }
        } else if let Some(failure) = &f.target.failure {
            f.error = Some((Field::Other, sentence(failure).into()));
        }
        f.first_field(cx)
    });
    let done = Rc::new(done);
    // A program is looked up off the UI thread, so the dialog closes once
    // that is done, or points at what is wrong.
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
                    let result = resolved.and_then(|spec| {
                        done(spec, cx).map_err(|e| (Field::Other, sentence(&format!("{e:#}")).into()))
                    });
                    match result {
                        Ok(()) => window.close_dialog(cx),
                        Err(error) => {
                            let input = form.update(cx, |f, cx| {
                                let input = f.field(error.0).cloned();
                                f.error = Some(error);
                                cx.notify();
                                input
                            });
                            if let Some(input) = input {
                                focus_field(&input, window, cx);
                            }
                        }
                    }
                })
                .ok();
            })
            .detach();
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        let (on_enter, on_press) = (submit.clone(), submit.clone());
        // The footer never scrolls away, unlike the field at fault in a
        // tall form, so the error shows there.
        let error = form
            .read(cx)
            .error
            .clone()
            .map(|(_, message)| div().flex_1().text_xs().text_color(cx.theme().danger).child(message));
        let ok_button = Button::new("decoder-ok")
            .primary()
            .label(ok)
            .on_click(move |_, window, cx| on_press(window, cx));
        let cancel_button = Button::new("decoder-cancel")
            .label("Cancel")
            .on_click(|_, window, cx| window.close_dialog(cx));
        dialog
            .title(title)
            .width(px(520.))
            .child(form.clone())
            .footer(
                DialogFooter::new()
                    .children(error)
                    .child(cancel_button)
                    .child(ok_button),
            )
            .on_ok(move |_, window, cx| {
                on_enter(window, cx);
                false
            })
    });
    focus_field(&first, window, cx);
}

/// A field the dialog can point an error at.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Port(&'static str),
    /// A number setting.
    Param(&'static str),
    /// A program's command.
    Command,
    /// A program's inputs.
    ProgramInputs,
    /// A program's settings.
    ProgramParams,
    Name,
    /// The decoder as a whole.
    Other,
}

struct DecoderForm {
    kind: usize,
    /// A field per input port of every kind, so switching kinds and back
    /// keeps what was typed.
    inputs: Vec<(usize, &'static str, Entity<InputState>)>,
    /// The chosen value of every choice, by kind and parameter.
    choices: BTreeMap<(usize, &'static str), &'static str>,
    /// A field per number setting of every kind.
    numbers: Vec<(usize, &'static str, Entity<InputState>)>,
    /// A program's command, as typed in a shell.
    command: Entity<InputState>,
    /// A program's inputs as `name=path` words.
    program_inputs: Entity<InputState>,
    /// A program's settings as `name=value` words.
    program_params: Entity<InputState>,
    name: Entity<InputState>,
    target: Target,
    error: Option<(Field, SharedString)>,
    _changes: Vec<Subscription>,
}

impl DecoderForm {
    fn new(editing: Option<DecoderSpec>, target: Target, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let kinds = derive::kinds();
        let h = &target.wave.hierarchy;
        let guesses: Vec<_> = kinds
            .iter()
            .map(|k| derive::guess_inputs(*k, &target.selected, h))
            .collect();
        // A new decoder starts as the first kind the selection fills in.
        let kind = match &editing {
            Some(e) if e.is_program() => Some(kinds.len()),
            Some(e) => kinds.iter().position(|k| k.key() == e.kind),
            None => kinds.iter().zip(&guesses).position(|(k, guess)| {
                !guess.is_empty() && k.ports().iter().all(|p| p.optional || guess.contains_key(p.name))
            }),
        }
        .unwrap_or(0);
        let mut inputs = Vec::new();
        let mut choices = BTreeMap::new();
        let mut numbers = Vec::new();
        let mut changes = Vec::new();
        for ((ix, k), guess) in kinds.iter().enumerate().zip(guesses) {
            let start = match &editing {
                Some(e) if ix == kind => e.inputs.clone(),
                _ => guess,
            };
            for port in k.ports() {
                let placeholder = if port.optional { "Optional" } else { "" };
                let value = start.get(port.name).cloned().unwrap_or_default();
                let field = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(placeholder)
                        .default_value(value)
                });
                changes.push(cx.subscribe(&field, Self::field_changed(Field::Port(port.name))));
                inputs.push((ix, port.name, field));
            }
            let editing = editing.as_ref().filter(|_| ix == kind);
            for param in k.params() {
                match param.kind {
                    ParamKind::Choice(list) => {
                        let chosen = editing.map_or("", |e| e.choice(param));
                        let key = list
                            .iter()
                            .find(|c| c.key == chosen)
                            .or(list.first())
                            .map_or("", |c| c.key);
                        choices.insert((ix, param.name), key);
                    }
                    ParamKind::Number { default, .. } => {
                        // A default stays empty, so the placeholder shows it.
                        let value = editing
                            .map(|e| e.number(param))
                            .filter(|&n| n != default)
                            .map(|n| n.to_string())
                            .unwrap_or_default();
                        let field = cx.new(|cx| {
                            InputState::new(window, cx)
                                .placeholder(default.to_string())
                                .default_value(value)
                        });
                        changes.push(cx.subscribe(&field, Self::field_changed(Field::Param(param.name))));
                        numbers.push((ix, param.name, field));
                    }
                }
            }
        }
        let program = editing.as_ref().filter(|e| e.is_program());
        let command_line = program
            .and_then(|e| e.program.as_ref())
            // As the user would write it in the waveform's folder, which
            // the command is read back from.
            .map(|p| command_line_in(p, &target.base))
            .unwrap_or_default();
        let command = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("python3 decode.py")
                .default_value(command_line)
        });
        changes.push(cx.subscribe(&command, Self::field_changed(Field::Command)));
        let words = match program {
            Some(e) => e.inputs.iter().map(|(port, path)| format!("{port}={path}")).collect(),
            None => selected_inputs(&target.selected, h),
        };
        let program_inputs = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("clk=top.clk data=top.data")
                .default_value(words.join(" "))
        });
        changes.push(cx.subscribe(&program_inputs, Self::field_changed(Field::ProgramInputs)));
        let settings: Vec<String> = program
            .map(|e| e.params.iter().map(|(k, v)| format!("{k}={v}")).collect())
            .unwrap_or_default();
        let program_params = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Optional, as in baud=115200 mode=fast")
                .default_value(settings.join(" "))
        });
        changes.push(cx.subscribe(&program_params, Self::field_changed(Field::ProgramParams)));
        let name = cx.new(|cx| {
            InputState::new(window, cx).default_value(editing.as_ref().map(|e| e.name.clone()).unwrap_or_default())
        });
        changes.push(cx.subscribe(&name, Self::field_changed(Field::Name)));
        let mut form = Self {
            kind,
            inputs,
            choices,
            numbers,
            command,
            program_inputs,
            program_params,
            name,
            target,
            error: None,
            _changes: changes,
        };
        form.update_name_placeholder(window, cx);
        form
    }

    /// Clears an error on a field once it is edited. The name's hint
    /// follows the name.
    fn field_changed(field: Field) -> impl Fn(&mut Self, Entity<InputState>, &InputEvent, &mut Context<Self>) {
        move |this, _, event, cx| {
            if !matches!(event, InputEvent::Change) {
                return;
            }
            if this
                .error
                .as_ref()
                .is_some_and(|(f, _)| *f == field || *f == Field::Other)
            {
                this.error = None;
            }
            cx.notify();
        }
    }

    /// The built-in kind chosen, `None` for a program.
    fn kind(&self) -> Option<&'static dyn DecoderKind> {
        derive::kinds().get(self.kind).copied()
    }

    fn kind_key(&self) -> &'static str {
        self.kind().map_or(derive::PROGRAM, |k| k.key())
    }

    /// The field focused when the dialog opens: the first required input
    /// left empty, else the name.
    fn first_field(&self, cx: &App) -> Entity<InputState> {
        let empty = |f: &&Entity<InputState>| f.read(cx).value().trim().is_empty();
        let first = match self.kind() {
            Some(kind) => kind
                .ports()
                .iter()
                .filter(|p| !p.optional)
                .filter_map(|p| self.input(p.name))
                .find(empty),
            None => [&self.command, &self.program_inputs].into_iter().find(empty),
        };
        first.unwrap_or(&self.name).clone()
    }

    /// The input an error points at, none for the decoder as a whole.
    fn field(&self, field: Field) -> Option<&Entity<InputState>> {
        match field {
            Field::Port(port) => self.input(port),
            Field::Param(param) => self.number(param),
            Field::Command => Some(&self.command),
            Field::ProgramInputs => Some(&self.program_inputs),
            Field::ProgramParams => Some(&self.program_params),
            Field::Name => Some(&self.name),
            Field::Other => None,
        }
    }

    fn number(&self, param: &str) -> Option<&Entity<InputState>> {
        self.numbers
            .iter()
            .find(|(k, p, _)| *k == self.kind && *p == param)
            .map(|(_, _, f)| f)
    }

    fn input(&self, port: &str) -> Option<&Entity<InputState>> {
        self.inputs
            .iter()
            .find(|(k, p, _)| *k == self.kind && *p == port)
            .map(|(_, _, f)| f)
    }

    fn default_name(&self) -> String {
        let key = self.kind_key();
        self.target
            .free_names
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, n)| n.clone())
            .unwrap_or_else(|| key.to_string())
    }

    fn update_name_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.default_name();
        self.name.update(cx, |n, cx| n.set_placeholder(name, window, cx));
    }

    fn set_kind(&mut self, kind: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.kind = kind;
        self.error = None;
        self.update_name_placeholder(window, cx);
        cx.notify();
    }

    /// The decoder as filled in, or the field that is wrong and why. A
    /// program is looked up off the UI thread.
    fn resolve(&self, cx: &App) -> Task<Result<DecoderSpec, (Field, SharedString)>> {
        match self.resolve_now(cx) {
            Err(e) => Task::ready(Err(e)),
            Ok(Resolved::Spec(spec)) => Task::ready(Ok(spec)),
            Ok(Resolved::Program { words, mut spec }) => {
                let base = self.target.base.clone();
                cx.background_spawn(async move {
                    let program = FilterSpec::from_command(&words, &base, |n| find_program(n, false))
                        .map_err(|e| (Field::Command, sentence(&e).into()))?;
                    spec.program = Some(program);
                    Ok(spec)
                })
            }
        }
    }

    /// What `resolve` can check on the UI thread: everything but whether
    /// a program's command names a program.
    fn resolve_now(&self, cx: &App) -> Result<Resolved, (Field, SharedString)> {
        let Some(kind) = self.kind() else {
            return self.resolve_program(cx);
        };
        let h = &self.target.wave.hierarchy;
        let mut inputs = BTreeMap::new();
        for port in kind.ports() {
            let Some(field) = self.input(port.name) else {
                continue;
            };
            let path = field.read(cx).value().trim().to_string();
            if path.is_empty() {
                if port.optional {
                    continue;
                }
                return Err((
                    Field::Port(port.name),
                    format!("Enter the signal for {}.", port.title).into(),
                ));
            }
            let Some(var) = h.resolve_path(&path) else {
                return Err((Field::Port(port.name), format!("{path} is not in the file.").into()));
            };
            if !port.kind.accepts(h.var(var).encoding) {
                return Err((
                    Field::Port(port.name),
                    format!("{} needs {}.", port.title, port.kind.describe()).into(),
                ));
            }
            inputs.insert(port.name.to_string(), path);
        }
        let name = self.resolve_name(cx)?;
        // Defaults stay out of the view file.
        let mut params = BTreeMap::new();
        for p in kind.params() {
            match p.kind {
                ParamKind::Choice(list) => {
                    let Some(chosen) = self.choices.get(&(self.kind, p.name)) else {
                        continue;
                    };
                    if Some(*chosen) != list.first().map(|c| c.key) {
                        params.insert(p.name.to_string(), ParamValue::Str(chosen.to_string()));
                    }
                }
                ParamKind::Number { default, min, max, .. } => {
                    let Some(field) = self.number(p.name) else {
                        continue;
                    };
                    let text = field.read(cx).value().trim().replace(['_', ','], "");
                    if text.is_empty() {
                        continue;
                    }
                    let n = text
                        .parse::<i64>()
                        .ok()
                        .filter(|n| (min..=max).contains(n))
                        .ok_or_else(|| {
                            (
                                Field::Param(p.name),
                                format!("{} takes a whole number from {min} to {max}.", p.title).into(),
                            )
                        })?;
                    if n != default {
                        params.insert(p.name.to_string(), ParamValue::Int(n));
                    }
                }
            }
        }
        let spec = DecoderSpec {
            name,
            kind: kind.key().to_string(),
            program: None,
            inputs,
            params,
        };
        derive::bind(&spec, h).map_err(|e| (Field::Other, sentence(&e.to_string()).into()))?;
        Ok(Resolved::Spec(spec))
    }

    /// A program's inputs and name, and the words of its command.
    fn resolve_program(&self, cx: &App) -> Result<Resolved, (Field, SharedString)> {
        let words = split_command(&self.command.read(cx).value());
        if words.is_empty() {
            return Err((
                Field::Command,
                "Enter the program that decodes, and its arguments.".into(),
            ));
        }
        let h = &self.target.wave.hierarchy;
        let text = self.program_inputs.read(cx).value().to_string();
        let mut inputs = BTreeMap::new();
        for word in text.split_whitespace() {
            let (port, path) = match word.split_once('=') {
                Some((port, path)) => (port.to_string(), path),
                None => (input_name(word.rsplit('.').next().unwrap_or(word)), word),
            };
            let err = |e: String| (Field::ProgramInputs, SharedString::from(e));
            if !derive::is_valid_name(&port) {
                return Err(err(format!(
                    "Name the input {path} with letters, digits, _ and - only."
                )));
            }
            if h.resolve_path(path).is_none() {
                return Err(err(format!("{path} is not in the file.")));
            }
            if inputs.insert(port.clone(), path.to_string()).is_some() {
                return Err(err(format!("Two inputs are named {port}.")));
            }
        }
        if inputs.is_empty() {
            return Err((
                Field::ProgramInputs,
                "Enter the signals the program reads, as in clk=top.clk.".into(),
            ));
        }
        let mut params = BTreeMap::new();
        for word in self.program_params.read(cx).value().split_whitespace() {
            let err = |e: String| (Field::ProgramParams, SharedString::from(e));
            let Some((name, value)) = word.split_once('=') else {
                return Err(err(format!("Write the setting {word} as name=value.")));
            };
            if !derive::is_valid_name(name) {
                return Err(err(format!(
                    "Name the setting {word} with letters, digits, _ and - only."
                )));
            }
            if params.insert(name.to_string(), ParamValue::parse(value)).is_some() {
                return Err(err(format!("Two settings are named {name}.")));
            }
        }
        let spec = DecoderSpec {
            name: self.resolve_name(cx)?,
            kind: derive::PROGRAM.to_string(),
            program: None,
            inputs,
            params,
        };
        Ok(Resolved::Program { words, spec })
    }

    /// The name typed, or the default one, if the view can take it.
    fn resolve_name(&self, cx: &App) -> Result<String, (Field, SharedString)> {
        let typed = self.name.read(cx).value().trim().to_string();
        let name = if typed.is_empty() { self.default_name() } else { typed };
        if !derive::is_valid_name(&name) {
            return Err((
                Field::Name,
                "Name the decoder with letters, digits, _ and - only.".into(),
            ));
        }
        if self.target.taken.contains(&name) {
            return Err((
                Field::Name,
                format!("Another decoder of the view is named {name}.").into(),
            ));
        }
        Ok(name)
    }
}

/// A decoder checked as far as the UI thread goes.
enum Resolved {
    Spec(DecoderSpec),
    /// A program decoder, whose command is still to be looked up.
    Program {
        words: Vec<String>,
        spec: DecoderSpec,
    },
}

/// An input name for a signal name: its letters, digits, `_` and `-`,
/// without a bit range, as `data` for `data[7:0]`.
fn input_name(signal: &str) -> String {
    let base = signal.split('[').next().unwrap_or(signal);
    let name: String = base
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if name.is_empty() { "in".to_string() } else { name }
}

/// `name=path` words for the selected signals, with names made unique.
fn selected_inputs(selected: &[VarId], h: &weft_core::Hierarchy) -> Vec<String> {
    let mut taken: Vec<String> = Vec::new();
    selected
        .iter()
        .map(|&v| {
            let base = input_name(&h.var(v).name);
            let name = (1..)
                .map(|n| if n == 1 { base.clone() } else { format!("{base}{n}") })
                .find(|n| !taken.contains(n))
                .expect("a free name");
            taken.push(name.clone());
            format!("{name}={}", h.var_path(v))
        })
        .collect()
}

impl Render for DecoderForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let label = |text: String| div().text_sm().font_weight(FontWeight::MEDIUM).child(text);
        let hint = |text: String| div().text_xs().text_color(theme.muted_foreground).child(text);
        let kind = self.kind();
        let kinds = derive::kinds();
        let this = cx.entity().downgrade();
        let mut form = v_flex().gap_4();
        if let Some(add) = self
            .target
            .add_project
            .clone()
            .filter(|_| !self.target.project.is_empty())
        {
            let buttons = self.target.project.iter().enumerate().map(|(ix, d)| {
                let tip: SharedString = match (&d.misfit, d.in_view) {
                    (Some(why), _) => format!("Cannot decode this file: {why}").into(),
                    (None, true) => "The view has it already.".into(),
                    (None, false) => format!("A {} decoder, as weft.toml sets it up.", kind_word(&d.spec)).into(),
                };
                let (add, name, this) = (add.clone(), d.spec.name.clone(), cx.entity().downgrade());
                Button::new(("project-decoder", ix))
                    .outline()
                    .small()
                    .label(d.spec.name.clone())
                    .disabled(d.misfit.is_some() || d.in_view)
                    .tooltip(tip)
                    .on_click(move |_, window, cx| match add(&name, cx) {
                        Ok(()) => window.close_dialog(cx),
                        Err(e) => {
                            this.update(cx, |f, cx| {
                                f.error = Some((Field::Other, sentence(&format!("{e:#}")).into()));
                                cx.notify();
                            })
                            .ok();
                        }
                    })
            });
            form = form.child(
                v_flex()
                    .gap_1p5()
                    .child(label("From weft.toml".into()))
                    .child(h_flex().flex_wrap().gap_1p5().children(buttons))
                    .child(hint("Set up in the project file. Click one to add it.".into())),
            );
        }
        if self.target.from_project {
            form = form.child(hint(
                "This decoder is set up in weft.toml, and the view follows edits of the file. A change \
                 saved here gives the view its own copy, which no longer does."
                    .into(),
            ));
        }
        let titles = kinds
            .iter()
            .map(|k| (k.key(), k.title()))
            .chain([(derive::PROGRAM, "Program")]);
        let group = ButtonGroup::new("decoder-kind")
            .outline()
            .small()
            .children(
                titles
                    .enumerate()
                    .map(|(ix, (key, title))| Button::new(key).label(title).selected(ix == self.kind)),
            )
            .on_click(move |clicks: &Vec<usize>, window, cx| {
                if let Some(&ix) = clicks.first() {
                    this.update(cx, |f, cx| f.set_kind(ix, window, cx)).ok();
                }
            });
        let summary = kind.map_or(
            "A program of yours that reads the inputs' changes and writes the outputs'.",
            |k| k.summary(),
        );
        form = form.child(
            v_flex()
                .gap_1p5()
                .child(label("Kind".into()))
                .child(h_flex().child(group))
                .child(hint(summary.into())),
        );
        if kind.is_none() {
            form = form
                .child(
                    v_flex()
                        .gap_1p5()
                        .child(label("Command".into()))
                        .child(Input::new(&self.command))
                        .child(hint(
                            "Runs in the folder of its script, once that folder is trusted.".into(),
                        )),
                )
                .child(
                    v_flex()
                        .gap_1p5()
                        .child(label("Inputs".into()))
                        .child(Input::new(&self.program_inputs))
                        .child(hint("Signals as name=path, separated by spaces.".into())),
                )
                .child(
                    v_flex()
                        .gap_1p5()
                        .child(label("Settings".into()))
                        .child(Input::new(&self.program_params))
                        .child(hint(
                            "The program reads each as a param line before the changes.".into(),
                        )),
                );
        }
        let ports = kind.map_or(&[][..], |k| k.ports());
        let params = kind.map_or(&[][..], |k| k.params());
        for port in ports {
            let Some(field) = self.input(port.name) else {
                continue;
            };
            form = form.child(
                v_flex()
                    .gap_1p5()
                    .child(label(port.title.into()))
                    .child(Input::new(field)),
            );
        }
        for param in params {
            let control = match param.kind {
                ParamKind::Choice(list) => {
                    let chosen = self.choices.get(&(self.kind, param.name)).copied().unwrap_or("");
                    let this = cx.entity().downgrade();
                    let (kind_ix, name) = (self.kind, param.name);
                    let group = ButtonGroup::new(SharedString::from(format!("decoder-param-{name}")))
                        .outline()
                        .small()
                        .children(
                            list.iter()
                                .map(|c| Button::new(c.key).label(c.title).selected(c.key == chosen)),
                        )
                        .on_click(move |clicks: &Vec<usize>, _, cx| {
                            if let Some(&ix) = clicks.first() {
                                this.update(cx, |f, cx| {
                                    f.choices.insert((kind_ix, name), list[ix].key);
                                    cx.notify();
                                })
                                .ok();
                            }
                        });
                    h_flex().child(group)
                }
                ParamKind::Number { unit, .. } => {
                    let Some(field) = self.number(param.name) else {
                        continue;
                    };
                    h_flex()
                        .gap_2()
                        .child(div().w(px(160.)).child(Input::new(field)))
                        .child(hint(unit.into()))
                }
            };
            form = form.child(v_flex().gap_1p5().child(label(param.title.into())).child(control));
        }
        let typed = self.name.read(cx).value().trim().to_string();
        let name = if typed.is_empty() { self.default_name() } else { typed };
        let outputs = match kind {
            Some(kind) => {
                // The first output with every input bound, as the hint's example.
                let example = DecoderSpec {
                    name: name.clone(),
                    kind: kind.key().to_string(),
                    program: None,
                    inputs: BTreeMap::new(),
                    params: BTreeMap::new(),
                };
                let bound = kind.ports().iter().map(|p| (p.name, Encoding::Bits(1))).collect();
                let first = kind.outputs(&example, &bound).first().map_or("output", |o| o.name);
                format!("Its outputs show as {}.", derive::path(&name, first))
            }
            None => format!(
                "Its outputs show as {}, named as the program declares them.",
                derive::path(&name, "output")
            ),
        };
        form.child(
            v_flex()
                .gap_1p5()
                .child(label("Name".into()))
                .child(Input::new(&self.name))
                .child(hint(outputs)),
        )
    }
}

/// The kind of decoder `spec` is, as a word for a hint.
fn kind_word(spec: &DecoderSpec) -> &str {
    match spec.kind() {
        Some(kind) => kind.title(),
        None => "program",
    }
}

/// An error message as a sentence.
fn sentence(message: &str) -> String {
    let mut chars = message.chars();
    let mut text = match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => return String::new(),
    };
    if !text.ends_with('.') {
        text.push('.');
    }
    text
}
