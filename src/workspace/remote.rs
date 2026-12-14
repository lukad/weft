//! Commands from other programs, applied to the open file. The transport is
//! in `crate::control`, the protocol in `weft_core::control`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::*;
use weft_core::bit;
use weft_core::control::{self, Command, Match, Reply, RowInfo, RowKind, SignalInfo, SignalValue, TimeArg, TimeValue};
use weft_core::derive::DecoderSpec;
use weft_core::format::format_value;
use weft_core::gtkw;
use weft_core::mapping::Warning;
use weft_core::model::EnumMap;
use weft_core::model::{Encoding, Hierarchy};
use weft_core::source::shifted;
use weft_core::view_file::{self, ViewFile};
use weft_core::{FilterSpec, Format, FormatContext, Radix, SignalId, Time, Value, VarId, Waveform};

use super::{Workspace, group_thousands, import_warnings};
use crate::control::ControlRequest;
use crate::control::server::lock;
use crate::document::{Document, NamesChoice, OutlineItem, Row, RowId, SignalRow, Source, Untrusted, map_name};
use crate::ui::hierarchy::{LARGE_IMPORT, scope_outline};
use crate::ui::trust_dialog::home_relative;

impl Workspace {
    /// Applies a command. Ones that need the file wait while it loads, and
    /// `open` answers once its load is over.
    pub fn handle_control(&mut self, request: ControlRequest, window: &mut Window, cx: &mut Context<Self>) {
        match &request.command {
            Command::Hello => {
                let mut reply = Reply::ok();
                reply.instance = Some(lock(&self.instance).clone());
                request.answer(reply);
            }
            Command::NewWindow { background } => {
                let background = *background;
                crate::windows::new_window_for_request(background, request, cx);
            }
            Command::Open {
                path,
                background,
                new_window: true,
            } => {
                let (path, background) = (path.clone(), *background);
                crate::windows::open_for_request(&path, background, request, cx);
            }
            Command::Open { path, background, .. } => {
                let (path, background) = (path.clone(), *background);
                self.control_open(path, background, request, window, cx);
            }
            Command::Close => {
                request.answer(Reply::ok());
                window.remove_window();
            }
            Command::Quit => crate::windows::quit_for_request(request, cx),
            _ if self.loading.is_some() => self.queued.push(request),
            _ => self.control_file(request, window, cx),
        }
    }

    fn control_open(
        &mut self,
        path: PathBuf,
        background: bool,
        request: ControlRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = std::path::absolute(&path).unwrap_or(path);
        if !path.is_file() {
            request.answer(Reply::error(format!("{} is not a file", path.display())));
            return;
        }
        // Whoever opened the file wants to look at it, unless they said that
        // they keep working elsewhere, as a build that reopens it might.
        if !background {
            cx.activate(true);
            window.activate_window();
        }
        let is_view = view_file::is_view(&path);
        let loading_it = self.loading.as_ref().is_some_and(|l| same_file(&l.path, &path));
        let showing_it = self.doc.as_ref().is_some_and(|d| same_file(&d.read(cx).path, &path));
        if is_view || !(loading_it || showing_it) {
            self.open_path(path, window, cx);
        } else if showing_it {
            self.reload_if_changed(window, cx);
        }
        if self.loading.is_some() {
            self.load_waiters.push(request);
        } else {
            request.answer(Reply::ok());
        }
    }

    /// Commands on the open file.
    fn control_file(&mut self, request: ControlRequest, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.doc.clone() else {
            request.answer(Reply::error("no file is open"));
            return;
        };
        match &request.command {
            Command::Add {
                paths,
                recursive,
                all,
                map,
                filter,
            } => {
                let names = match (map, filter) {
                    (None, None) => None,
                    (Some(map), None) => Some(Names::Map(map.clone())),
                    (None, Some(filter)) => Some(Names::Filter(filter.clone())),
                    (Some(_), Some(_)) => {
                        request.answer(Reply::error("add takes a value map or a filter, not both"));
                        return;
                    }
                };
                let (paths, recursive, all) = (paths.clone(), *recursive, *all);
                add(doc, paths, recursive, all, names, request, cx);
            }
            Command::Map { path, rows } => {
                let (path, rows) = (path.clone(), rows.clone());
                load_map(doc, path, rows, request, cx);
            }
            Command::Filter { filter, rows } => {
                let (filter, rows) = (filter.clone(), rows.clone());
                load_filter(doc, filter, rows, request, cx);
            }
            Command::Decode { decoder } => {
                let decoder = decoder.clone();
                request.answer(add_decoder(doc, decoder, cx).unwrap_or_else(Reply::error));
            }
            Command::Reload => {
                self.reload(window, cx);
                self.load_waiters.push(request);
            }
            Command::View { path } => {
                let path = path.clone();
                apply_view(doc, path, request, window, cx);
            }
            Command::Signals { patterns, recursive } => {
                let (patterns, recursive) = (patterns.clone(), *recursive);
                list_signals(doc, patterns, recursive, request, cx);
            }
            Command::Get { paths, time, radix } => {
                let (paths, time, radix) = (paths.clone(), time.clone(), *radix);
                get(doc, paths, time, radix, request, cx);
            }
            Command::Export { path } => {
                let Some(waves) = self.waves.clone() else {
                    request.answer(Reply::error("no file is open"));
                    return;
                };
                let export = waves.update(cx, |w, cx| w.export(path.clone(), window, cx));
                cx.spawn(async move |_, _| {
                    request.answer(match export.await {
                        Ok(()) => Reply::ok(),
                        Err(e) => Reply::error(format!("{e:#}")),
                    });
                })
                .detach();
            }
            Command::Save { path } => {
                let Some(path) = path.clone().or_else(|| doc.read(cx).view_path.clone()) else {
                    request.answer(Reply::error("the view has no file yet, give a path to save it to"));
                    return;
                };
                let save = super::save_view_file(&doc, path, cx);
                cx.spawn(async move |_, _| {
                    request.answer(match save.await {
                        Ok(()) => Reply::ok(),
                        Err(e) => Reply::error(format!("{e:#}")),
                    });
                })
                .detach();
            }
            command => {
                let reply = doc.update(cx, |d, cx| {
                    let reply = apply(d, command);
                    cx.notify();
                    reply
                });
                request.answer(reply.unwrap_or_else(Reply::error));
            }
        }
    }

    /// Called when a load ends, with what the GTKWave save file opened
    /// with it left out, or its error if it failed.
    pub(super) fn control_loaded(
        &mut self,
        outcome: Result<Vec<String>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.publish_instance(cx);
        for waiter in std::mem::take(&mut self.load_waiters) {
            waiter.answer(match &outcome {
                Ok(warnings) => Reply {
                    warnings: warnings.clone(),
                    ..Reply::ok()
                },
                Err(e) => Reply::error(e.clone()),
            });
        }
        // Ones that find a new load running wait for that one.
        for request in std::mem::take(&mut self.queued) {
            self.handle_control(request, window, cx);
        }
    }

    /// A newer open replaced a load that someone was waiting for.
    pub(super) fn control_superseded(&mut self, by: &Path) {
        for waiter in std::mem::take(&mut self.load_waiters) {
            waiter.answer(Reply::error(format!(
                "{} was opened before this file finished loading",
                by.display()
            )));
        }
    }

    /// Keeps what `hello` reports in step with the window.
    pub(super) fn publish_instance(&self, cx: &App) {
        let file = self.doc.as_ref().map(|d| {
            let path = d.read(cx).path.clone();
            dunce::canonicalize(&path).unwrap_or(path)
        });
        let mut instance = lock(&self.instance);
        instance.file = file;
        instance.loading = self.loading.is_some();
    }
}

pub(super) fn same_file(a: &Path, b: &Path) -> bool {
    a == b || matches!((dunce::canonicalize(a), dunce::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

/// The commands that finish right away.
fn apply(d: &mut Document, command: &Command) -> Result<Reply, String> {
    let mut warnings = Vec::new();
    match command {
        Command::Goto { time } => {
            let t = clamp(d, time.resolve(&d.time_format())?, &mut warnings);
            d.move_cursor_to(t);
        }
        Command::Zoom { start, end } => {
            let tf = d.time_format();
            let span = d.span();
            let (a, b) = (start.resolve(&tf)?, end.resolve(&tf)?);
            if b <= a {
                return Err("the end of the range has to come after its start".into());
            }
            // A range that misses the file has nothing to show.
            if a >= span.end {
                return Err(format!("{} is past the end at {}", tf.format(a), tf.format(span.end)));
            }
            if b <= span.start {
                return Err(format!(
                    "{} is before the start at {}",
                    tf.format(b),
                    tf.format(span.start)
                ));
            }
            let (a, b) = (clamp(d, a, &mut warnings), clamp(d, b, &mut warnings));
            d.show_range(a as f64, b as f64);
        }
        Command::ZoomFit => d.zoom_fit(),
        Command::Marker { time, name } => {
            let t = clamp(d, time.resolve(&d.time_format())?, &mut warnings);
            d.place_marker(t, name.clone().map(Into::into));
        }
        Command::Remove { paths } => return Ok(remove(d, paths)),
        Command::RemoveMarkers { names, all } => remove_markers(d, names, *all, &mut warnings)?,
        Command::Baseline { time } => {
            let t = match time {
                Some(time) => Some(clamp(d, time.resolve(&d.time_format())?, &mut warnings)),
                None => None,
            };
            d.set_baseline(t);
        }
        Command::Cursor => {
            let t = d.cursor.ok_or("the cursor is not placed, place it with goto")?;
            return Ok(Reply {
                time: Some(TimeValue::new(t, &d.time_format())),
                ..Reply::ok()
            });
        }
        Command::Rows => {
            return Ok(Reply {
                rows: Some(d.rows.iter().map(|r| row_info(d, r)).collect()),
                ..Reply::ok()
            });
        }
        Command::Hello
        | Command::NewWindow { .. }
        | Command::Open { .. }
        | Command::Add { .. }
        | Command::Map { .. }
        | Command::Filter { .. }
        | Command::Decode { .. }
        | Command::View { .. }
        | Command::Signals { .. }
        | Command::Get { .. }
        | Command::Save { .. }
        | Command::Export { .. }
        | Command::Close
        | Command::Quit
        | Command::Reload => {
            return Err("this command is handled elsewhere".into());
        }
    }
    Ok(Reply {
        warnings,
        ..Reply::ok()
    })
}

/// Keeps a time inside the file's span. One outside it is not an error, and
/// the warning tells the caller where it went.
fn clamp(d: &Document, t: Time, warnings: &mut Vec<String>) -> Time {
    let (t, warning) = control::clamp_time(t, d.span(), &d.time_format());
    warnings.extend(warning);
    t
}

fn remove(d: &mut Document, paths: &[String]) -> Reply {
    let mut used = vec![false; paths.len()];
    let mut ids = HashSet::new();
    // The names of the groups the row is in, outermost first.
    let mut groups: Vec<&str> = Vec::new();
    for row in &d.rows {
        groups.truncate(row.depth.into());
        match row.as_signal() {
            Some(signal) => {
                for (i, pattern) in paths.iter().enumerate() {
                    if control::path_matches(pattern, &signal.path) {
                        used[i] = true;
                        ids.insert(row.id);
                    }
                }
            }
            None => {
                groups.push(row.alias.as_ref().unwrap_or(&row.name));
                for (i, pattern) in paths.iter().enumerate() {
                    if names_group(pattern, &groups) {
                        used[i] = true;
                        ids.insert(row.id);
                    }
                }
            }
        }
    }
    let before = d.rows.len();
    let warnings: Vec<String> = paths
        .iter()
        .zip(&used)
        .filter(|(_, used)| !**used)
        .map(|(p, _)| format!("no row matches \"{p}\""))
        .collect();
    if ids.is_empty() {
        return Reply {
            warnings,
            ..Reply::error("nothing to remove")
        };
    }
    d.remove_rows(&ids);
    Reply {
        count: Some(before - d.rows.len()),
        warnings,
        ..Reply::ok()
    }
}

/// Whether a pattern like `cpu/` or `core/cpu/` names the last group in
/// `groups`. Its names have to match the end of `groups`.
fn names_group(pattern: &str, groups: &[&str]) -> bool {
    let Some(names) = pattern.trim().strip_suffix('/') else {
        return false;
    };
    let names: Vec<&str> = names.split('/').collect();
    names.len() <= groups.len() && groups[groups.len() - names.len()..] == names[..]
}

fn remove_markers(d: &mut Document, names: &[String], all: bool, warnings: &mut Vec<String>) -> Result<(), String> {
    if all {
        d.clear_markers();
        return Ok(());
    }
    let mut ids = Vec::new();
    for name in names {
        match d.markers.iter().find(|m| m.name.as_ref() == name.as_str()) {
            Some(m) => ids.push(m.id),
            None => warnings.push(format!("no marker is named \"{name}\"")),
        }
    }
    if ids.is_empty() {
        return Err("no marker to remove".into());
    }
    d.remove_markers(&ids);
    Ok(())
}

fn row_info(d: &Document, row: &Row) -> RowInfo {
    let name = row.alias.as_ref().unwrap_or(&row.name).to_string();
    match row.as_signal() {
        Some(s) => RowInfo {
            kind: RowKind::Signal,
            depth: row.depth,
            name,
            path: Some(s.path.clone()),
            format: s.width().and_then(|w| s.format.badge(w)),
            shift: (s.shift != 0).then(|| d.shift_text(s.shift)),
            missing: s.source.is_none(),
        },
        None => RowInfo {
            kind: RowKind::Group,
            depth: row.depth,
            name,
            path: None,
            format: None,
            shift: None,
            missing: false,
        },
    }
}

/// Lists the signals of the file off the UI thread, as a large design has
/// many.
fn list_signals(doc: Entity<Document>, patterns: Vec<String>, recursive: bool, request: ControlRequest, cx: &mut App) {
    let wave = doc.read(cx).wave.clone();
    cx.background_spawn(async move {
        let h = &wave.hierarchy;
        let listed = control::signals_of(h, &patterns, recursive);
        let signals = listed
            .vars
            .iter()
            .map(|&v| SignalInfo {
                path: h.var_path(v),
                width: h.var(v).width(),
            })
            .collect();
        request.answer(Reply {
            signals: Some(signals),
            warnings: listed.warnings(),
            ..Reply::ok()
        });
    })
    .detach();
}

/// What `get` reads: a signal of the file, or a signal row, which may show
/// a decoder output.
enum Target {
    Var(VarId),
    Row(RowId),
}

/// Reads values at a time. The signals are matched and loaded off the UI
/// thread, then formatted as their rows show them.
fn get(
    doc: Entity<Document>,
    paths: Vec<String>,
    time: Option<TimeArg>,
    radix: Option<Radix>,
    request: ControlRequest,
    cx: &mut App,
) {
    let d = doc.read(cx);
    let mut warnings = Vec::new();
    let t = match (&time, d.cursor) {
        (Some(time), _) => match time.resolve(&d.time_format()) {
            Ok(t) => clamp(d, t, &mut warnings),
            Err(e) => return request.answer(Reply::error(e)),
        },
        (None, Some(t)) => t,
        (None, None) => return request.answer(Reply::error("the cursor is not placed, ask for a time like @1us")),
    };
    // Without paths every signal row is read. Rows of decoder outputs, bits
    // and combined vectors match here, as the file does not have them.
    let rows: Vec<(RowId, &SignalRow)> = d
        .rows
        .iter()
        .filter_map(|r| Some((r.id, r.as_signal()?)))
        .filter(|(_, s)| {
            paths.is_empty()
                || matches!(
                    s.source,
                    Some(Source::Derived(_) | Source::Bit(..) | Source::Combined(_))
                ) && paths.iter().any(|p| control::path_matches(p, &s.path))
        })
        .collect();
    let row_signals: Vec<SignalId> = rows
        .iter()
        .filter_map(|(_, s)| match s.source {
            Some(Source::File(id)) => Some(id),
            _ => None,
        })
        .collect();
    let row_paths: Vec<String> = rows.iter().map(|(_, s)| s.path.clone()).collect();
    let rows: Vec<RowId> = rows.into_iter().map(|(id, _)| id).collect();
    let wave = d.wave.clone();
    let doc = doc.downgrade();
    cx.spawn(async move |cx| {
        let listed = {
            let wave = wave.clone();
            let paths = paths.clone();
            cx.background_spawn(async move {
                let listed = (!paths.is_empty()).then(|| control::signals_of(&wave.hierarchy, &paths, false));
                let h = &wave.hierarchy;
                let mut ids = row_signals;
                ids.extend(listed.iter().flat_map(|l| l.vars.iter().map(|&v| h.var(v).signal)));
                wave.ensure_loaded(&ids);
                listed
            })
            .await
        };
        let mut targets = Vec::new();
        if let Some(mut listed) = listed {
            // A pattern that names a decoder output did match.
            listed
                .unmatched
                .retain(|p| !row_paths.iter().any(|path| control::path_matches(p, path)));
            warnings.extend(listed.warnings());
            targets.extend(listed.vars.into_iter().map(Target::Var));
        }
        targets.extend(rows.into_iter().map(Target::Row));
        let reply = doc
            .read_with(cx, |d, _| read_values(d, &wave, t, &targets, radix, warnings))
            .unwrap_or_else(|_| Reply::error("the file was closed"));
        request.answer(reply);
    })
    .detach();
}

/// The values of `targets` at `t`, for `get`.
fn read_values(
    d: &Document,
    wave: &Arc<Waveform>,
    t: Time,
    targets: &[Target],
    radix: Option<Radix>,
    mut warnings: Vec<String>,
) -> Reply {
    if !Arc::ptr_eq(&d.wave, wave) {
        return Reply::error("the file was reloaded while its signals were read, run the command again");
    }
    if targets.is_empty() {
        let error = if warnings.is_empty() {
            "no signal rows are shown, name the signals to read"
        } else {
            "nothing to read"
        };
        return Reply {
            warnings,
            ..Reply::error(error)
        };
    }
    let h = &d.wave.hierarchy;
    let tf = d.time_format();
    let text = |value: Value, row: Option<&SignalRow>, enum_map: Option<&EnumMap>| {
        if value.is_gap() {
            return None;
        }
        let plain = FormatContext {
            time: Some(tf),
            ..FormatContext::default()
        };
        Some(match (radix, row) {
            (Some(radix), _) => format_value(&value, &Format::new(radix), &plain),
            (None, Some(s)) => format_value(&value, &s.format, &d.format_context(s)),
            (None, None) => format_value(
                &value,
                &Format::new(d.default_radix),
                &FormatContext { enum_map, ..plain },
            ),
        })
    };
    let mut values = Vec::new();
    for target in targets {
        let (path, row, data, enum_map) = match *target {
            Target::Var(v) => {
                let var = h.var(v);
                // The first row that shows the signal says how, and when.
                let row = d
                    .rows
                    .iter()
                    .filter_map(Row::as_signal)
                    .find(|s| s.var == Some(v) && matches!(s.source, Some(Source::File(_))));
                let data = d
                    .wave
                    .signal(var.signal)
                    .map(|data| shifted(data, row.map_or(0, |s| s.shift)));
                (h.var_path(v), row, data, var.enum_map.as_deref())
            }
            Target::Row(id) => {
                let Some(row) = d.index_of(id).map(|ix| &d.rows[ix]) else {
                    continue;
                };
                let Some(s) = row.as_signal() else {
                    continue;
                };
                (s.path.clone(), Some(s), d.signal(row), s.enum_map.as_deref())
            }
        };
        let Some(data) = data else {
            warnings.push(match row {
                Some(s) if s.source.is_none() => format!("{path} is not in the file"),
                _ => format!("{path} has no data yet"),
            });
            values.push(SignalValue { path, value: None });
            continue;
        };
        let value = data.value_at(t).and_then(|v| text(v, row, enum_map));
        values.push(SignalValue { path, value });
    }
    Reply {
        time: Some(TimeValue::new(t, &tf)),
        values: Some(values),
        warnings,
        ..Reply::ok()
    }
}

/// Where `add` points the rows it adds for value names.
enum Names {
    Map(PathBuf),
    Filter(FilterSpec),
}

/// Matches the patterns off the UI thread, then adds what they found. With
/// a map or filter, it is loaded and the rows use it, in one undo step.
/// When the add fails, the map or filter stays out. A filter waits where the
/// folder is not trusted, and the reply warns about it.
fn add(
    doc: Entity<Document>,
    paths: Vec<String>,
    recursive: bool,
    all: bool,
    names: Option<Names>,
    request: ControlRequest,
    cx: &mut App,
) {
    let wave = doc.read(cx).wave.clone();
    let doc = doc.downgrade();
    cx.spawn(async move |cx| {
        let found = {
            let wave = wave.clone();
            cx.background_spawn(async move { find(&wave.hierarchy, &paths, recursive) })
                .await
        };
        let Some(names) = names else {
            let reply = doc
                .update(cx, |d, cx| {
                    let reply = insert(d, &wave, found, all, cx);
                    cx.notify();
                    reply
                })
                .unwrap_or_else(|_| Reply::error("the file was closed"));
            request.answer(reply);
            return;
        };
        let reply = Rc::new(RefCell::new(Reply::ok()));
        let out = reply.clone();
        let then = move |d: &mut Document, choice: NamesChoice, cx: &mut Context<Document>| {
            let vars: HashSet<VarId> = found
                .items
                .iter()
                .filter_map(|(_, i)| match i {
                    OutlineItem::Var(v) => Some(*v),
                    OutlineItem::Group(_) | OutlineItem::Bit(..) => None,
                })
                .collect();
            let reply = insert(d, &wave, found, all, cx);
            let ok = reply.ok;
            if ok {
                // Rows that were shown already take the names too.
                for row in &mut d.rows {
                    if let Some(s) = row.as_signal_mut()
                        && s.var.is_some_and(|v| vars.contains(&v))
                    {
                        s.names_choice = choice.clone();
                    }
                }
            }
            *out.borrow_mut() = reply;
            ok
        };
        let answer = match names {
            Names::Map(map) => {
                let name = map_name(&map);
                let then = move |d: &mut Document, map: &Path, cx: &mut Context<Document>| {
                    then(d, NamesChoice::File(map.to_path_buf()), cx)
                };
                let Ok(task) = doc.update(cx, |d, cx| d.load_map(map, then, cx)) else {
                    request.answer(Reply::error("the file was closed"));
                    return;
                };
                task.await
                    .map(|warnings| with_map_warnings(reply.take(), &name, &warnings))
            }
            Names::Filter(spec) => {
                let task = doc.update(cx, |d, cx| {
                    let choice = NamesChoice::Filter(Box::new(spec.clone()));
                    let task = d.load_filter(spec.clone(), move |d, cx| then(d, choice, cx), cx);
                    (task, untrusted_filter(d, &spec))
                });
                let Ok((task, waits)) = task else {
                    request.answer(Reply::error("the file was closed"));
                    return;
                };
                task.await.map(|()| with_warning(reply.take(), waits))
            }
        };
        request.answer(answer.unwrap_or_else(|e| Reply::error(format!("{e:#}"))));
    })
    .detach();
}

/// Loads a value map, points the rows matching `rows` at it, and answers
/// once the map is in.
fn load_map(doc: Entity<Document>, path: PathBuf, rows: Vec<String>, request: ControlRequest, cx: &mut App) {
    let name = map_name(&path);
    let reply = Rc::new(RefCell::new(Reply::ok()));
    let out = reply.clone();
    let then = move |d: &mut Document, map: &Path, _: &mut Context<Document>| {
        *out.borrow_mut() = point_rows(d, &rows, NamesChoice::File(map.to_path_buf()));
        true
    };
    let task = doc.update(cx, |d, cx| d.load_map(path, then, cx));
    cx.spawn(async move |_| {
        request.answer(match task.await {
            Ok(warnings) => with_map_warnings(reply.take(), &name, &warnings),
            Err(e) => Reply::error(format!("{e:#}")),
        });
    })
    .detach();
}

/// Applies a view file, Weft's or a GTKWave save file, to the open waveform.
/// It is read off the UI thread, as its programs are looked up on the PATH,
/// which may wait for the shell's. What an import leaves out comes back as
/// warnings, and the window shows them too, as opening the file there does.
fn apply_view(doc: Entity<Document>, path: PathBuf, request: ControlRequest, window: &mut Window, cx: &mut App) {
    let window = window.window_handle();
    let read = {
        let path = path.clone();
        cx.background_spawn(async move {
            if !gtkw::is_gtkw(&path) {
                return ViewFile::load(&path).map(|view| (view, None));
            }
            let mut import = gtkw::read(&path)?;
            import.view.resolve_files(&path);
            Ok((import.view, Some(import.warnings)))
        })
    };
    let doc = doc.downgrade();
    cx.spawn(async move |cx| {
        let reply = match read.await {
            Ok((view, imported)) => doc
                .update(cx, |d, cx| {
                    let mut reply = Reply::ok();
                    match imported {
                        Some(mut warnings) => {
                            warnings.extend(d.import_view(view, &path, cx));
                            reply.warnings = warnings;
                        }
                        None => d.open_view(&view, path.clone(), cx),
                    }
                    cx.notify();
                    reply
                })
                .unwrap_or_else(|_| Reply::error("the file was closed")),
            Err(e) => Reply::error(format!("{e:#}")),
        };
        if reply.ok {
            let imported = gtkw::is_gtkw(&path).then_some((path.as_path(), reply.warnings.as_slice()));
            window
                .update(cx, |_, window, cx| import_warnings(imported, window, cx))
                .ok();
        }
        request.answer(reply);
    })
    .detach();
}

/// Starts a value filter, points the rows matching `rows` at it, and
/// answers once it runs, or with a warning when it waits for the folder to
/// be trusted.
fn load_filter(doc: Entity<Document>, spec: FilterSpec, rows: Vec<String>, request: ControlRequest, cx: &mut App) {
    let reply = Rc::new(RefCell::new(Reply::ok()));
    let out = reply.clone();
    let choice = NamesChoice::Filter(Box::new(spec.clone()));
    let then = move |d: &mut Document, _: &mut Context<Document>| {
        *out.borrow_mut() = point_rows(d, &rows, choice);
        true
    };
    let (task, waits) = doc.update(cx, |d, cx| {
        let task = d.load_filter(spec.clone(), then, cx);
        (task, untrusted_filter(d, &spec))
    });
    cx.spawn(async move |_| {
        request.answer(match task.await {
            Ok(()) => with_warning(reply.take(), waits),
            Err(e) => Reply::error(format!("{e:#}")),
        });
    })
    .detach();
}

/// Adds a decoder, or changes the one of its name. One of the project file
/// stands in for a kind Weft does not know. Warns when its program waits for
/// the folder to be trusted.
fn add_decoder(doc: Entity<Document>, asked: DecoderSpec, cx: &mut App) -> Result<Reply, String> {
    let spec = doc.read(cx).decoder_from(asked)?;
    doc.update(cx, |d, cx| {
        let name = spec.name.clone();
        // One whose rows were removed is not in the way.
        d.prune_decoders();
        if d.decoder(&name).is_some() {
            d.replace_decoder(&name, spec, cx)
        } else {
            d.add_decoder(spec, None, cx)
        }
        .map_err(|e| format!("{e:#}"))?;
        let waits = untrusted(d, |u| u.what == "Decoder" && u.name == name);
        Ok(with_warning(Reply::ok(), waits))
    })
}

/// Says that the value filter `spec` did not run, as its folder is not
/// trusted.
fn untrusted_filter(d: &Document, spec: &FilterSpec) -> Option<String> {
    untrusted(d, |u| u.what == "Value filter" && u.program == *spec)
}

/// Says that the first program `is` picks did not run, as its folder is
/// not trusted. The window asks about the folder.
fn untrusted(d: &Document, is: impl Fn(&Untrusted) -> bool) -> Option<String> {
    let u = d.untrusted().into_iter().find(is)?;
    Some(format!(
        "{} {} does not run until you trust {}, Weft asks about it in its window",
        u.what.to_lowercase(),
        u.name,
        home_relative(&u.root)
    ))
}

fn with_warning(mut reply: Reply, warning: Option<String>) -> Reply {
    reply.warnings.extend(warning);
    reply
}

/// Adds the lines a map file had to skip to a reply, so the command fails
/// like one where something did not match.
fn with_map_warnings(mut reply: Reply, name: &str, warnings: &[Warning]) -> Reply {
    reply
        .warnings
        .extend(warnings.iter().map(|w| format!("value map {name}: {w}")));
    reply
}

/// Sets where the signal rows matching `patterns` get value names.
fn point_rows(d: &mut Document, patterns: &[String], choice: NamesChoice) -> Reply {
    if patterns.is_empty() {
        return Reply::ok();
    }
    let mut used = vec![false; patterns.len()];
    let mut count = 0;
    for row in &mut d.rows {
        let Some(s) = row.as_signal_mut() else {
            continue;
        };
        let mut hit = false;
        for (i, pattern) in patterns.iter().enumerate() {
            if control::path_matches(pattern, &s.path) {
                used[i] = true;
                hit = true;
            }
        }
        if hit {
            s.names_choice = choice.clone();
            count += 1;
        }
    }
    let warnings = patterns
        .iter()
        .zip(&used)
        .filter(|(_, used)| !**used)
        .map(|(p, _)| format!("no row matches \"{p}\""))
        .collect();
    Reply {
        count: Some(count),
        warnings,
        ..Reply::ok()
    }
}

struct Found {
    items: Vec<(u8, OutlineItem)>,
    warnings: Vec<String>,
}

/// Signals come in as they are, scopes as groups like the signal browser
/// adds them, and a bit of a vector, `(3)top.bus[7:0]`, as a bit row.
fn find(h: &Hierarchy, paths: &[String], recursive: bool) -> Found {
    let mut items = Vec::new();
    let mut warnings = Vec::new();
    // Runs of patterns without bits are matched together, which drops
    // repeats. `insert` drops the rest.
    for run in paths.chunk_by(|a, b| is_bit(a) == is_bit(b)) {
        if !is_bit(&run[0]) {
            find_signals(h, run, recursive, &mut items, &mut warnings);
            continue;
        }
        for pattern in run {
            let (i, vector) = bit::split_path(pattern.trim()).expect("a bit path");
            let Some(var) = h.resolve_path(vector) else {
                warnings.push(format!("nothing matches \"{vector}\""));
                continue;
            };
            match h.var(var).encoding {
                Encoding::Bits(w) if i < w && w > 1 => items.push((0, OutlineItem::Bit(var, i))),
                Encoding::Bits(w) if w > 1 => warnings.push(format!(
                    "{} has bits 0 to {}, counted from the left",
                    h.var_path(var),
                    w - 1
                )),
                _ => warnings.push(format!("{} is not a vector of bits", h.var_path(var))),
            }
        }
    }
    Found { items, warnings }
}

fn is_bit(pattern: &str) -> bool {
    bit::split_path(pattern.trim()).is_some()
}

fn find_signals(
    h: &Hierarchy,
    patterns: &[String],
    recursive: bool,
    items: &mut Vec<(u8, OutlineItem)>,
    warnings: &mut Vec<String>,
) {
    let matched = control::match_paths(h, patterns);
    warnings.extend(matched.unmatched.iter().map(|p| format!("nothing matches \"{p}\"")));
    for m in matched.items {
        match m {
            Match::Var(v) => items.push((0, OutlineItem::Var(v))),
            Match::Scope(s) => {
                let outline = scope_outline(h, s, recursive);
                if outline.is_empty() {
                    warnings.push(format!(
                        "{} has no signals of its own, add it recursively to get its nested scopes",
                        h.scope_path(s)
                    ));
                }
                items.extend(outline);
            }
        }
    }
}

/// Adds what `find` found in `wave`. A reload in the meantime makes the
/// found signals point into the old file, so the add stops there.
fn insert(d: &mut Document, wave: &Arc<Waveform>, found: Found, all: bool, cx: &mut Context<Document>) -> Reply {
    if !Arc::ptr_eq(&d.wave, wave) {
        return Reply::error("the file was reloaded while its signals were matched, run the command again");
    }
    let Found { items, warnings } = found;
    if items.is_empty() {
        return Reply {
            warnings,
            ..Reply::error("nothing to add")
        };
    }
    let shown: HashSet<_> = d.rows.iter().filter_map(Row::var).collect();
    // So are bits, which never sit in a group.
    let mut shown_bits: HashSet<(VarId, u32)> = d
        .rows
        .iter()
        .filter_map(|r| {
            let s = r.as_signal()?;
            match s.source {
                Some(Source::Bit(_, i)) => Some((s.var?, i)),
                _ => None,
            }
        })
        .collect();
    let items: Vec<_> = without_shown(items, shown)
        .into_iter()
        .filter(|(_, item)| match item {
            OutlineItem::Bit(v, i) => shown_bits.insert((*v, *i)),
            _ => true,
        })
        .collect();
    let count = items
        .iter()
        .filter(|(_, i)| !matches!(i, OutlineItem::Group(_)))
        .count();
    if count > LARGE_IMPORT && !all {
        return Reply::error(format!(
            "that adds {} signals and loads every one of them, pass --all to go ahead",
            group_thousands(count)
        ));
    }
    if !items.is_empty() {
        d.add_outline(&items, None, cx);
    }
    Reply {
        count: Some(count),
        warnings,
        ..Reply::ok()
    }
}

/// Leaves out the signals that are on screen already or came earlier in
/// `items`, and the groups that end up with no signal below them. So a
/// script that runs the same `add` again adds nothing.
fn without_shown(items: Vec<(u8, OutlineItem)>, mut shown: HashSet<VarId>) -> Vec<(u8, OutlineItem)> {
    let items: Vec<_> = items
        .into_iter()
        .filter(|(_, item)| match item {
            OutlineItem::Var(v) => shown.insert(*v),
            OutlineItem::Group(_) | OutlineItem::Bit(..) => true,
        })
        .collect();
    // A group's contents are the items after it that sit deeper.
    let keep: Vec<bool> = (0..items.len())
        .map(|i| match &items[i] {
            (depth, OutlineItem::Group(_)) => items[i + 1..]
                .iter()
                .take_while(|(d, _)| d > depth)
                .any(|(_, item)| matches!(item, OutlineItem::Var(_))),
            (_, OutlineItem::Var(_) | OutlineItem::Bit(..)) => true,
        })
        .collect();
    items
        .into_iter()
        .zip(keep)
        .filter(|(_, keep)| *keep)
        .map(|(item, _)| item)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use weft_core::VarId;

    use super::without_shown;
    use crate::document::OutlineItem::{self, Group, Var};

    fn var(i: u32) -> OutlineItem {
        Var(VarId(i))
    }

    fn shown(ids: &[u32]) -> HashSet<VarId> {
        ids.iter().map(|&i| VarId(i)).collect()
    }

    #[test]
    fn adding_again_adds_nothing() {
        let items = vec![
            (0, Group("alu".into())),
            (1, var(0)),
            (1, var(1)),
            (1, Group("sub".into())),
            (2, var(2)),
            (0, var(3)),
        ];
        assert_eq!(without_shown(items.clone(), shown(&[])), items);
        // `sub` has nothing new left, `alu` still brings signal 0.
        assert_eq!(
            without_shown(items.clone(), shown(&[1, 2])),
            [(0, Group("alu".into())), (1, var(0)), (0, var(3))]
        );
        assert!(without_shown(items, shown(&[0, 1, 2, 3])).is_empty());
        // A signal named twice in one request comes once.
        assert_eq!(
            without_shown(vec![(0, var(5)), (0, Group("g".into())), (1, var(5))], shown(&[])),
            [(0, var(5))]
        );
    }
}

#[cfg(test)]
mod read_tests {
    use std::path::Path;
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use weft_core::control::{Command, Reply, RowKind, TimeArg};
    use weft_core::{OpenOptions, Progress, Radix, Waveform};

    use super::{apply, find, get, insert, list_signals};
    use crate::control::ControlRequest;
    use crate::document::{Document, OutlineItem};

    /// basic.vcd in ns: top { clk, count[7:0], bus[3:0], temp, tick,
    /// cpu { pc[31:0], clk, wide[159:0] } }
    fn open(cx: &mut TestAppContext) -> Entity<Document> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/weft-core/tests/data/basic.vcd");
        let wave = Arc::new(Waveform::open(&path, &OpenOptions::default(), &Progress::new()).unwrap());
        cx.new(|cx| Document::new("basic.vcd".into(), wave, Radix::Hex, cx))
    }

    /// Shows `paths`, in a group when `group` is given.
    fn show(cx: &mut TestAppContext, doc: &Entity<Document>, group: Option<&str>, paths: &[&str]) {
        doc.update(cx, |d, cx| {
            let h = &d.wave.hierarchy;
            let depth = u8::from(group.is_some());
            let mut items: Vec<(u8, OutlineItem)> =
                group.map(|g| (0, OutlineItem::Group(g.into()))).into_iter().collect();
            items.extend(
                paths
                    .iter()
                    .map(|p| (depth, OutlineItem::Var(h.resolve_path(p).unwrap()))),
            );
            d.add_outline(&items, None, cx);
        });
    }

    fn ask(cx: &mut TestAppContext, doc: &Entity<Document>, command: Command) -> Reply {
        let (request, mut rx) = ControlRequest::new(command.clone());
        cx.update(|cx| match command {
            Command::Get { paths, time, radix } => get(doc.clone(), paths, time, radix, request, cx),
            Command::Signals { patterns, recursive } => list_signals(doc.clone(), patterns, recursive, request, cx),
            command => {
                let reply = doc.update(cx, |d, _| apply(d, &command));
                request.answer(reply.unwrap_or_else(Reply::error));
            }
        });
        cx.run_until_parked();
        rx.try_recv().unwrap().expect("the command was not answered")
    }

    fn get_at(paths: &[&str], time: Option<&str>, radix: Option<Radix>) -> Command {
        Command::Get {
            paths: paths.iter().map(|p| p.to_string()).collect(),
            time: time.map(TimeArg::from),
            radix,
        }
    }

    fn values(reply: &Reply) -> Vec<(String, Option<String>)> {
        let values = reply.values.as_ref().expect("no values in the reply");
        values.iter().map(|v| (v.path.clone(), v.value.clone())).collect()
    }

    fn pair(path: &str, value: Option<&str>) -> (String, Option<String>) {
        (path.to_string(), value.map(str::to_string))
    }

    #[gpui_kit::test]
    fn add_takes_bits_of_vectors(cx: &mut TestAppContext) {
        let doc = open(cx);
        let paths = [
            "top.clk",
            "(0)top.count[7:0]",
            "(1)top.count",
            "(9)top.count[7:0]",
            "(0)top.temp",
            "(0)top.nope",
            "top.bus",
        ]
        .map(String::from);
        doc.update(cx, |d, cx| {
            let wave = d.wave.clone();
            let found = find(&wave.hierarchy, &paths, false);
            assert_eq!(
                found.warnings,
                [
                    "top.count[7:0] has bits 0 to 7, counted from the left",
                    "top.temp is not a vector of bits",
                    "nothing matches \"top.nope\"",
                ]
            );
            let reply = insert(d, &wave, found, false, cx);
            assert_eq!(reply.count, Some(4));
            let shown: Vec<&str> = d.rows.iter().map(|r| r.as_signal().unwrap().path.as_str()).collect();
            assert_eq!(
                shown,
                ["top.clk", "(0)top.count[7:0]", "(1)top.count[7:0]", "top.bus[3:0]"],
                "in the order asked"
            );
            // A bit shows apart from its vector, which can still be added.
            let found = find(
                &wave.hierarchy,
                &paths[1..3]
                    .iter()
                    .cloned()
                    .chain(["top.count".into()])
                    .collect::<Vec<_>>(),
                false,
            );
            let reply = insert(d, &wave, found, false, cx);
            assert_eq!(reply.count, Some(1), "the bits shown already do not count");
            assert_eq!(d.rows.len(), 5);
            assert_eq!(d.rows[4].as_signal().unwrap().path, "top.count[7:0]");
            d.build_envelopes(cx);
        });
        cx.run_until_parked();
        doc.update(cx, |d, cx| d.build_envelopes(cx));
        // At 12 ns count is 0xa5, so its left bit is 1.
        let reply = ask(cx, &doc, get_at(&["(0)top.count[7:0]"], Some("12ns"), None));
        assert_eq!(values(&reply), [pair("(0)top.count[7:0]", Some("1"))], "{reply:?}");
    }

    #[gpui_kit::test]
    fn get_reads_in_the_rows_format(cx: &mut TestAppContext) {
        let doc = open(cx);
        show(cx, &doc, None, &["top.count[7:0]"]);
        doc.update(cx, |d, _| {
            let s = d.rows[0].as_signal_mut().unwrap();
            s.format.radix = Radix::Unsigned;
        });
        // At 12 ns count is 0xa5. Its row shows decimal, pc has no row and
        // shows in the default radix.
        let reply = ask(cx, &doc, get_at(&["top.count", "top.cpu.pc"], Some("12ns"), None));
        assert!(reply.ok, "{reply:?}");
        assert_eq!(reply.time.as_ref().unwrap().ticks, 12);
        assert_eq!(
            values(&reply),
            [
                pair("top.count[7:0]", Some("165")),
                pair("top.cpu.pc[31:0]", Some("00000000"))
            ]
        );
        let reply = ask(cx, &doc, get_at(&["top.count"], Some("12"), Some(Radix::Bin)));
        assert_eq!(values(&reply), [pair("top.count[7:0]", Some("10100101"))]);
        let reply = ask(cx, &doc, get_at(&["top.temp"], Some("12ns"), None));
        assert_eq!(values(&reply), [pair("top.temp", Some("-2.25"))]);
        // And at the row's time: 3 ns later, count is still 0 at 12 ns.
        doc.update(cx, |d, _| d.rows[0].as_signal_mut().unwrap().shift = 3);
        let reply = ask(cx, &doc, get_at(&["top.count"], Some("12ns"), None));
        assert_eq!(values(&reply), [pair("top.count[7:0]", Some("0"))]);
        let reply = ask(cx, &doc, get_at(&[], Some("13ns"), None));
        assert_eq!(values(&reply), [pair("top.count[7:0]", Some("165"))]);
    }

    #[gpui_kit::test]
    fn get_reads_globs_rows_and_the_cursor(cx: &mut TestAppContext) {
        let doc = open(cx);
        let reply = ask(cx, &doc, get_at(&["top.clk"], None, None));
        assert!(!reply.ok);
        assert!(reply.error.unwrap().contains("cursor is not placed"));

        doc.update(cx, |d, _| d.set_cursor(20));
        let reply = ask(cx, &doc, get_at(&["top.cpu.*", "top.nope"], None, None));
        assert!(reply.ok, "{reply:?}");
        assert_eq!(reply.time.as_ref().unwrap().text, "20 ns");
        let read = values(&reply);
        assert_eq!(read.len(), 3);
        assert_eq!(read[0], pair("top.cpu.pc[31:0]", Some("deadbeef")));
        assert_eq!(read[1], pair("top.cpu.clk", Some("0")));
        assert_eq!(reply.warnings, ["nothing matches \"top.nope\""]);

        // Without paths, every signal row in order.
        let reply = ask(cx, &doc, get_at(&[], None, None));
        assert!(!reply.ok);
        show(cx, &doc, Some("g"), &["top.bus[3:0]", "top.clk"]);
        let reply = ask(cx, &doc, get_at(&[], None, None));
        assert_eq!(
            values(&reply),
            [pair("top.bus[3:0]", Some("x")), pair("top.clk", Some("0"))]
        );
        // Past the end the last values hold, with a warning.
        let reply = ask(cx, &doc, get_at(&["top.clk"], Some("1ms"), None));
        assert!(reply.ok);
        assert_eq!(reply.warnings.len(), 1);
    }

    #[gpui_kit::test]
    fn signals_rows_and_the_cursor_answer(cx: &mut TestAppContext) {
        let doc = open(cx);
        let all = ask(
            cx,
            &doc,
            Command::Signals {
                patterns: vec![],
                recursive: false,
            },
        );
        assert_eq!(all.signals.unwrap().len(), 8);
        let cpu = ask(
            cx,
            &doc,
            Command::Signals {
                patterns: vec!["top.cpu".into()],
                recursive: false,
            },
        );
        let cpu = cpu.signals.unwrap();
        assert_eq!(
            cpu.iter().map(|s| s.path.as_str()).collect::<Vec<_>>(),
            ["top.cpu.pc[31:0]", "top.cpu.clk", "top.cpu.wide[159:0]"]
        );
        assert_eq!(cpu[2].width, Some(160));

        assert!(!ask(cx, &doc, Command::Cursor).ok);
        doc.update(cx, |d, _| d.set_cursor(1500));
        assert_eq!(ask(cx, &doc, Command::Cursor).time.unwrap().text, "1.5 us");

        show(cx, &doc, Some("cpu"), &["top.cpu.pc[31:0]", "top.cpu.clk"]);
        let rows = ask(cx, &doc, Command::Rows).rows.unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(
            (rows[0].kind, rows[0].depth, rows[0].name.as_str()),
            (RowKind::Group, 0, "cpu")
        );
        assert_eq!(rows[1].path.as_deref(), Some("top.cpu.pc[31:0]"));
        assert_eq!((rows[1].depth, rows[1].format.as_deref()), (1, Some("hex")));
        assert_eq!(rows[2].format, None);
    }

    #[gpui_kit::test]
    fn remove_takes_groups_by_name(cx: &mut TestAppContext) {
        let doc = open(cx);
        doc.update(cx, |d, cx| {
            let h = &d.wave.hierarchy;
            let var = |p: &str| OutlineItem::Var(h.resolve_path(p).unwrap());
            let items = vec![
                (0, OutlineItem::Group("core".into())),
                (1, OutlineItem::Group("cpu".into())),
                (2, var("top.cpu.pc")),
                (1, var("top.clk")),
                (0, OutlineItem::Group("cpu".into())),
                (1, var("top.count")),
                (0, var("top.bus")),
            ];
            d.add_outline(&items, None, cx);
        });
        let remove = |paths: &[&str]| Command::Remove {
            paths: paths.iter().map(|p| p.to_string()).collect(),
        };
        let names = |cx: &mut TestAppContext| {
            doc.read_with(cx, |d, _| d.rows.iter().map(|r| r.name.to_string()).collect::<Vec<_>>())
        };

        let reply = ask(cx, &doc, remove(&["core/cpu/", "nope/"]));
        assert_eq!(reply.count, Some(2), "the group and its row");
        assert_eq!(reply.warnings, ["no row matches \"nope/\""]);
        assert_eq!(names(cx), ["core", "clk", "cpu", "count[7:0]", "bus[3:0]"]);
        // A group's name alone finds it at any depth.
        let reply = ask(cx, &doc, remove(&["cpu/", "top.bus"]));
        assert_eq!(reply.count, Some(3));
        assert_eq!(names(cx), ["core", "clk"]);
        assert!(!ask(cx, &doc, remove(&["clk/"])).ok, "a signal is no group");
    }

    #[gpui_kit::test]
    fn markers_and_the_baseline_come_and_go(cx: &mut TestAppContext) {
        let doc = open(cx);
        let marker = |time: &str, name: &str| Command::Marker {
            time: time.into(),
            name: Some(name.into()),
        };
        for (time, name) in [("2ns", "a"), ("4ns", "b"), ("6ns", "c")] {
            assert!(ask(cx, &doc, marker(time, name)).ok);
        }
        let markers = |cx: &mut TestAppContext| {
            doc.read_with(cx, |d, _| {
                d.markers.iter().map(|m| m.name.to_string()).collect::<Vec<_>>()
            })
        };
        let reply = ask(
            cx,
            &doc,
            Command::RemoveMarkers {
                names: vec!["a".into(), "c".into(), "z".into()],
                all: false,
            },
        );
        assert!(reply.ok);
        assert_eq!(reply.warnings, ["no marker is named \"z\""]);
        assert_eq!(markers(cx), ["b"]);
        doc.update(cx, |d, cx| assert!(d.undo(cx)));
        assert_eq!(markers(cx), ["a", "b", "c"], "one undo brings both back");
        let none = Command::RemoveMarkers {
            names: vec!["z".into()],
            all: false,
        };
        assert_eq!(ask(cx, &doc, none).error.as_deref(), Some("no marker to remove"));
        let all = Command::RemoveMarkers {
            names: vec![],
            all: true,
        };
        assert!(ask(cx, &doc, all).ok);
        assert!(markers(cx).is_empty());

        let at = |time: &str| Command::Baseline {
            time: Some(time.into()),
        };
        assert!(ask(cx, &doc, at("5ns")).ok);
        assert_eq!(doc.read_with(cx, |d, _| d.baseline), Some(5));
        let past = ask(cx, &doc, at("99ns"));
        assert_eq!((past.ok, past.warnings.len()), (true, 1), "kept in the file");
        assert_eq!(doc.read_with(cx, |d, _| d.baseline), Some(20));
        assert!(ask(cx, &doc, Command::Baseline { time: None }).ok);
        assert_eq!(doc.read_with(cx, |d, _| d.baseline), None);
    }
}
