//! Commands from other programs, applied to the open file. The transport is
//! in `crate::control`, the protocol in `weft_core::control`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::*;
use weft_core::control::{self, Command, Match, Reply};
use weft_core::derive::DecoderSpec;
use weft_core::mapping::Warning;
use weft_core::model::Hierarchy;
use weft_core::view_file::{self, ViewFile};
use weft_core::{FilterSpec, Time, VarId, Waveform};

use super::{Workspace, group_thousands};
use crate::control::ControlRequest;
use crate::control::server::lock;
use crate::document::{Document, NamesChoice, OutlineItem, Row, Untrusted, map_name};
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
            Command::Open { path } => {
                let path = path.clone();
                self.control_open(path, request, window, cx);
            }
            _ if self.loading.is_some() => self.queued.push(request),
            _ => self.control_file(request, window, cx),
        }
    }

    fn control_open(&mut self, path: PathBuf, request: ControlRequest, window: &mut Window, cx: &mut Context<Self>) {
        let path = std::path::absolute(&path).unwrap_or(path);
        if !path.is_file() {
            request.answer(Reply::error(format!("{} is not a file", path.display())));
            return;
        }
        // Whoever opened the file wants to look at it.
        cx.activate(true);
        window.activate_window();
        let is_view = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(view_file::EXTENSION));
        let loading_it = self.loading.as_ref().is_some_and(|l| same_file(&l.path, &path));
        let showing_it = self.doc.as_ref().is_some_and(|d| same_file(&d.read(cx).path, &path));
        if is_view || !(loading_it || showing_it) {
            if let Err(e) = self.try_open_path(path, window, cx) {
                self.error(e.clone(), window, cx);
                request.answer(Reply::error(e));
                return;
            }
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
                apply_view(doc, path, request, cx);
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

    /// Called when a load ends, with its error if it failed.
    pub(super) fn control_loaded(&mut self, outcome: Result<(), String>, window: &mut Window, cx: &mut Context<Self>) {
        self.publish_instance(cx);
        for waiter in std::mem::take(&mut self.load_waiters) {
            waiter.answer(match &outcome {
                Ok(()) => Reply::ok(),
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

fn same_file(a: &Path, b: &Path) -> bool {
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
        Command::Hello
        | Command::Open { .. }
        | Command::Add { .. }
        | Command::Map { .. }
        | Command::Filter { .. }
        | Command::Decode { .. }
        | Command::View { .. }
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
    for row in &d.rows {
        let Some(signal) = row.as_signal() else {
            continue;
        };
        for (i, pattern) in paths.iter().enumerate() {
            if control::path_matches(pattern, &signal.path) {
                used[i] = true;
                ids.insert(row.id);
            }
        }
    }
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
        count: Some(ids.len()),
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
                    OutlineItem::Group(_) => None,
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
                    let choice = NamesChoice::Filter(spec.clone());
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

/// Applies a view file to the open waveform. It is read off the UI thread,
/// as its programs are looked up on the PATH, which may wait for the shell's.
fn apply_view(doc: Entity<Document>, path: PathBuf, request: ControlRequest, cx: &mut App) {
    let read = {
        let path = path.clone();
        cx.background_spawn(async move { ViewFile::load(&path) })
    };
    let doc = doc.downgrade();
    cx.spawn(async move |cx| {
        let reply = match read.await {
            Ok(view) => doc
                .update(cx, |d, cx| {
                    d.apply_view(&view, cx);
                    d.view_path = Some(path);
                    cx.notify();
                    Reply::ok()
                })
                .unwrap_or_else(|_| Reply::error("the file was closed")),
            Err(e) => Reply::error(format!("{e:#}")),
        };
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
    let choice = NamesChoice::Filter(spec.clone());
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
/// adds them.
fn find(h: &Hierarchy, paths: &[String], recursive: bool) -> Found {
    let matched = control::match_paths(h, paths);
    let mut warnings: Vec<String> = matched
        .unmatched
        .iter()
        .map(|p| format!("nothing matches \"{p}\""))
        .collect();
    let mut items = Vec::new();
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
    Found { items, warnings }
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
    let items = without_shown(items, shown);
    let count = items.iter().filter(|(_, i)| matches!(i, OutlineItem::Var(_))).count();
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
            OutlineItem::Group(_) => true,
        })
        .collect();
    // A group's contents are the items after it that sit deeper.
    let keep: Vec<bool> = (0..items.len())
        .map(|i| match &items[i] {
            (depth, OutlineItem::Group(_)) => items[i + 1..]
                .iter()
                .take_while(|(d, _)| d > depth)
                .any(|(_, item)| matches!(item, OutlineItem::Var(_))),
            (_, OutlineItem::Var(_)) => true,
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
