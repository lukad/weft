//! The signal browser: a virtualized scope tree plus fuzzy search over full
//! paths, and below it the decoders of the project file.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use weft_core::Waveform;
use weft_core::derive::DecoderSpec;
use weft_core::model::{Encoding, Hierarchy, ScopeId, VarId, VarKind};
use weft_core::search::SearchHit;

use crate::actions::*;
use crate::document::{Document, DocumentEvent, OutlineItem, ProjectDecoder};
use crate::workspace::group_thousands;

const ROW_HEIGHT: f32 = 24.0;
const INDENT: f32 = 14.0;
const MAX_RESULTS: usize = 5000;
/// Imports of more signals than this ask first, since every one is loaded.
pub const LARGE_IMPORT: usize = 2000;

#[derive(Clone)]
enum Item {
    Scope { id: ScopeId, depth: u16 },
    Var { id: VarId, depth: u16 },
    Hit { hit: Arc<SearchHit> },
}

impl Item {
    /// Identity that survives re-flattening the tree.
    fn key(&self) -> (bool, u32) {
        match self {
            Item::Scope { id, .. } => (true, id.0),
            Item::Var { id, .. } => (false, id.0),
            Item::Hit { hit } => (false, hit.var.0),
        }
    }

    fn var(&self) -> Option<VarId> {
        match self {
            Item::Var { id, .. } => Some(*id),
            Item::Hit { hit } => Some(hit.var),
            Item::Scope { .. } => None,
        }
    }
}

/// Dragged from the browser onto the waveform rows.
#[derive(Clone)]
pub struct VarDrag {
    /// What a drop adds: plain signals, or a module as a group.
    pub items: Vec<(u8, OutlineItem)>,
    pub label: SharedString,
}

impl VarDrag {
    fn vars(vars: impl IntoIterator<Item = VarId>, label: SharedString) -> Self {
        let items = vars.into_iter().map(|v| (0, OutlineItem::Var(v))).collect();
        Self { items, label }
    }
}

/// A module as a group named after it, holding its signals. With
/// `recursive`, its submodules follow inside it as groups of their own. A
/// module with no signals of its own gives nothing without `recursive`.
pub fn scope_outline(h: &Hierarchy, id: ScopeId, recursive: bool) -> Vec<(u8, OutlineItem)> {
    if !recursive && h.scope(id).vars.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut stack = vec![(id, 0u8)];
    while let Some((s, depth)) = stack.pop() {
        let scope = h.scope(s);
        out.push((depth, OutlineItem::Group(scope.name.to_string().into())));
        out.extend(scope.vars.iter().map(|&v| (depth + 1, OutlineItem::Var(v))));
        if recursive {
            stack.extend(scope.scopes.iter().rev().map(|&c| (c, depth + 1)));
        }
    }
    out
}

/// A decoder of the project file dragged onto the waveform rows.
#[derive(Clone)]
pub struct DecoderDrag {
    pub spec: DecoderSpec,
    pub label: SharedString,
}

struct DragPreview(SharedString);

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px_2()
            .py_1()
            .rounded(theme.radius)
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .text_xs()
            .text_color(theme.popover_foreground)
            .shadow_md()
            .child(self.0.clone())
    }
}

pub struct HierarchyPanel {
    doc: Entity<Document>,
    wave: Arc<Waveform>,
    focus: FocusHandle,
    input: Entity<InputState>,
    query: String,
    expanded: HashSet<ScopeId>,
    items: Vec<Item>,
    marked: HashSet<VarId>,
    selected: Option<usize>,
    anchor: Option<usize>,
    scroll: UniformListScrollHandle,
    /// The item a context menu was opened on.
    menu_item: Option<usize>,
    /// Whether the decoder list is open.
    decoders_open: bool,
    /// The decoder picked in the list, by name. Picking one clears the
    /// tree's selection and the other way round.
    decoder_pick: Option<SharedString>,
    searching: bool,
    _search: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl HierarchyPanel {
    pub fn new(doc: Entity<Document>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            // Not `clean_on_escape`: that keeps every Escape, so the search
            // could never be left. `leave_search` clears it instead.
            InputState::new(window, cx).placeholder("Search signals")
        });
        let subscriptions = vec![
            cx.subscribe_in(&input, window, Self::on_input_event),
            // Shown signals are highlighted, so follow row changes.
            cx.observe(&doc, |_, _, cx| cx.notify()),
            cx.subscribe(&doc, |this, doc, event, cx| match event {
                DocumentEvent::Reloaded => {
                    this.wave = doc.read(cx).wave.clone();
                    this.rebuild(cx);
                }
                DocumentEvent::SearchReady => {
                    if !this.query.is_empty() {
                        this.run_search(cx);
                    }
                }
                DocumentEvent::SourceChanged
                | DocumentEvent::MapProblems { .. }
                | DocumentEvent::FilterProblem { .. }
                | DocumentEvent::ProgramsBlocked
                | DocumentEvent::ProjectProblem { .. }
                | DocumentEvent::DecoderProblem { .. } => {}
            }),
        ];
        let wave = doc.read(cx).wave.clone();
        let mut this = Self {
            doc,
            wave,
            focus: cx.focus_handle(),
            input,
            query: String::new(),
            expanded: HashSet::new(),
            items: Vec::new(),
            marked: HashSet::new(),
            selected: None,
            anchor: None,
            scroll: UniformListScrollHandle::new(),
            menu_item: None,
            decoders_open: true,
            decoder_pick: None,
            searching: false,
            _search: None,
            _subscriptions: subscriptions,
        };
        this.expand_initial();
        this.rebuild(cx);
        this
    }

    /// Opens the top scopes, and one more level when there is a single top.
    fn expand_initial(&mut self) {
        let h = &self.wave.hierarchy;
        let tops = h.top_scopes().to_vec();
        for &t in &tops {
            self.expanded.insert(t);
        }
        if tops.len() == 1 {
            let children = h.scope(tops[0]).scopes.clone();
            if children.len() == 1 {
                self.expanded.insert(children[0]);
            }
        }
    }

    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Escape in the search field clears the search. From the field or the
    /// list it then goes on to the workspace, which gives the waves focus.
    fn leave_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let in_field = self.input.read(cx).focus_handle(cx).is_focused(window);
        if in_field && !self.input.read(cx).value().is_empty() {
            self.input.update(cx, |input, cx| input.clean(window, cx));
        }
        cx.propagate();
    }

    fn on_input_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.query = input.read(cx).value().to_string();
                self.rebuild(cx);
            }
            InputEvent::PressEnter { .. } => {
                if self.marked.is_empty()
                    && let Some(var) = self.items.first().and_then(Item::var)
                {
                    self.add_vars(vec![var], window, cx);
                } else {
                    self.add_marked(false, window, cx);
                }
            }
            _ => {}
        }
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.anchor = None;
        if self.query.trim().is_empty() {
            self._search = None;
            self.searching = false;
            self.items = self.flatten_tree();
            cx.notify();
        } else {
            self.run_search(cx);
        }
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.doc.read(cx).search.clone() else {
            self.searching = true;
            self.items.clear();
            cx.notify();
            return;
        };
        self.searching = true;
        let query = self.query.clone();
        self._search = Some(cx.spawn(async move |this, cx| {
            let hits = cx
                .background_spawn(async move { index.search(&query, MAX_RESULTS) })
                .await;
            this.update(cx, |this, cx| {
                this.searching = false;
                this.items = hits.into_iter().map(|h| Item::Hit { hit: Arc::new(h) }).collect();
                this.marked.clear();
                this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn flatten_tree(&self) -> Vec<Item> {
        let h = &self.wave.hierarchy;
        let mut out = Vec::new();
        let mut stack: Vec<(ScopeId, u16)> = h.top_scopes().iter().rev().map(|&s| (s, 0)).collect();
        // Vars at the root come first, before any scope.
        for &v in h.top_vars() {
            out.push(Item::Var { id: v, depth: 0 });
        }
        while let Some((s, depth)) = stack.pop() {
            out.push(Item::Scope { id: s, depth });
            if !self.expanded.contains(&s) {
                continue;
            }
            let scope = h.scope(s);
            // Vars are pushed after the scope's sub-scopes so they sit right under
            // the scope header. Emitting vars here and children on the stack keeps
            // the order: vars first, then sub-scopes.
            for &v in &scope.vars {
                out.push(Item::Var {
                    id: v,
                    depth: depth + 1,
                });
            }
            for &c in scope.scopes.iter().rev() {
                stack.push((c, depth + 1));
            }
        }
        out
    }

    fn toggle_scope(&mut self, id: ScopeId, cx: &mut Context<Self>) {
        if !self.expanded.remove(&id) {
            self.expanded.insert(id);
        }
        let selected_key = self.selected.and_then(|i| self.items.get(i)).map(Item::key);
        self.items = self.flatten_tree();
        self.selected = selected_key.and_then(|k| self.items.iter().position(|i| i.key() == k));
        cx.notify();
    }

    fn click_item(&mut self, ix: usize, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(ix).cloned() else {
            return;
        };
        self.focus.focus(window, cx);
        self.decoder_pick = None;
        match item {
            // Toggled in `click_scope`, on release, so dragging a scope
            // leaves it as it is.
            Item::Scope { .. } => {
                self.selected = Some(ix);
                cx.notify();
            }
            Item::Var { .. } | Item::Hit { .. } if ev.click_count >= 2 => {
                if let Some(var) = item.var() {
                    self.add_vars(vec![var], window, cx);
                }
            }
            _ => {
                let var = item.var().expect("var item");
                let m = ev.modifiers;
                if m.platform || m.control {
                    if !self.marked.remove(&var) {
                        self.marked.insert(var);
                    }
                    self.anchor = Some(ix);
                } else if m.shift {
                    let a = self.anchor.unwrap_or(ix);
                    let (lo, hi) = if a <= ix { (a, ix) } else { (ix, a) };
                    self.marked = self.items[lo..=hi].iter().filter_map(Item::var).collect();
                } else {
                    self.marked.clear();
                    self.marked.insert(var);
                    self.anchor = Some(ix);
                }
                self.selected = Some(ix);
                cx.notify();
            }
        }
    }

    fn click_scope(&mut self, ix: usize, ev: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Item::Scope { id, .. }) = self.items.get(ix).cloned() else {
            return;
        };
        if ev.click_count() == 2 && ev.modifiers().alt {
            self.add_scope(id, false, window, cx);
        } else {
            self.toggle_scope(id, cx);
        }
    }

    /// Selects the item under a right click, so the menu acts on it. A
    /// signal outside the marked set becomes the only marked one.
    fn right_click_item(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(ix) else {
            return;
        };
        self.focus.focus(window, cx);
        self.decoder_pick = None;
        if let Some(var) = item.var()
            && !self.marked.contains(&var)
        {
            self.marked.clear();
            self.marked.insert(var);
            self.anchor = Some(ix);
        }
        self.selected = Some(ix);
        self.menu_item = Some(ix);
        cx.notify();
    }

    fn marked_vars(&self) -> Vec<VarId> {
        self.items
            .iter()
            .filter_map(Item::var)
            .filter(|v| self.marked.contains(v))
            .collect()
    }

    /// Adds the marked signals, or the selected module's own signals. With
    /// `recursive`, a selected module brings its submodules' signals too.
    fn add_marked(&mut self, recursive: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(name) = self.decoder_pick.clone() {
            self.add_decoder(&name, cx);
            return;
        }
        match self.selected.and_then(|i| self.items.get(i)).cloned() {
            Some(Item::Scope { id, .. }) => self.add_scope(id, recursive, window, cx),
            selected => {
                let mut vars = self.marked_vars();
                if vars.is_empty() {
                    vars.extend(selected.and_then(|item| item.var()));
                }
                self.add_vars(vars, window, cx);
            }
        }
    }

    /// Adds a module as a group of its signals, with its submodules as
    /// groups inside it with `recursive`. Very large imports ask first.
    fn add_scope(&mut self, id: ScopeId, recursive: bool, window: &mut Window, cx: &mut Context<Self>) {
        let h = &self.wave.hierarchy;
        let items = scope_outline(h, id, recursive);
        let count = items.iter().filter(|(_, i)| matches!(i, OutlineItem::Var(_))).count();
        if count == 0 {
            return;
        }
        if count <= LARGE_IMPORT {
            self.doc.update(cx, |doc, cx| doc.add_outline(&items, None, cx));
            return;
        }
        let title = format!("Add {} signals?", group_thousands(count));
        let description = format!(
            "Every signal in {} will be loaded, which can take a while and use a lot of memory.",
            h.scope_path(id)
        );
        let items: Arc<[(u8, OutlineItem)]> = items.into();
        let doc = self.doc.downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let items = items.clone();
            let doc = doc.clone();
            alert
                .title(title.clone())
                .description(description.clone())
                .ok_text("Add Signals")
                .show_cancel(true)
                .on_ok(move |_, _, cx| {
                    doc.update(cx, |doc, cx| doc.add_outline(&items, None, cx)).ok();
                    true
                })
        });
    }

    fn add_vars(&mut self, vars: Vec<VarId>, _window: &mut Window, cx: &mut Context<Self>) {
        if vars.is_empty() {
            return;
        }
        self.doc.update(cx, |doc, cx| doc.add_vars(&vars, None, cx));
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.items.is_empty() {
            return;
        }
        self.decoder_pick = None;
        let cur = self.selected.map_or(-1, |s| s as isize);
        let next = (cur + delta).clamp(0, self.items.len() as isize - 1) as usize;
        self.selected = Some(next);
        if let Some(var) = self.items[next].var() {
            self.marked.clear();
            self.marked.insert(var);
            self.anchor = Some(next);
        }
        self.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn expand_selected(&mut self, expand: bool, cx: &mut Context<Self>) {
        let Some(Item::Scope { id, .. }) = self.selected.and_then(|i| self.items.get(i)).cloned() else {
            return;
        };
        if self.expanded.contains(&id) != expand {
            self.toggle_scope(id, cx);
        }
    }

    fn render_items(&mut self, range: Range<usize>, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let shown: HashSet<VarId> = self.doc.read(cx).rows.iter().filter_map(|r| r.var()).collect();
        let h = &self.wave.hierarchy;
        range
            .filter_map(|ix| self.items.get(ix).cloned().map(|item| (ix, item)))
            .map(|(ix, item)| {
                let is_selected = self.selected == Some(ix);
                let is_marked = item.var().is_some_and(|v| self.marked.contains(&v));
                let row = h_flex()
                    .id(("h-item", ix))
                    .h(px(ROW_HEIGHT))
                    .w_full()
                    .pr_2()
                    .gap_1p5()
                    .items_center()
                    .text_sm()
                    .rounded(theme.radius)
                    .when(is_marked || is_selected, |r| r.bg(theme.list_active))
                    .when(!(is_marked || is_selected), |r| r.hover(|s| s.bg(theme.list_hover)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| this.click_item(ix, ev, window, cx)),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| this.right_click_item(ix, window, cx)),
                    );
                match &item {
                    Item::Scope { id, depth } => {
                        let scope = h.scope(*id);
                        let open = self.expanded.contains(id);
                        let empty = scope.scopes.is_empty() && scope.vars.is_empty();
                        // Dragging a module drags it as a group of its own signals.
                        let drag = (!scope.vars.is_empty()).then(|| VarDrag {
                            items: scope_outline(h, *id, false),
                            label: format!("{} ({} signals)", scope.name, scope.vars.len()).into(),
                        });
                        row.pl(px(4.0 + *depth as f32 * INDENT))
                            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                this.click_scope(ix, ev, window, cx)
                            }))
                            .when_some(drag, |row, drag| {
                                row.on_drag(drag, |d: &VarDrag, _, _, cx| cx.new(|_| DragPreview(d.label.clone())))
                            })
                            .child(div().w(px(14.)).flex_none().when(!empty, |d| {
                                d.child(
                                    Icon::new(if open {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .xsmall()
                                    .text_color(theme.muted_foreground),
                                )
                            }))
                            .child(Icon::new(IconName::Frame).xsmall().text_color(theme.blue))
                            .child(div().truncate().child(scope.name.to_string()))
                            .child(div().ml_auto().text_xs().text_color(theme.muted_foreground).child(
                                if scope.vars.is_empty() {
                                    String::new()
                                } else {
                                    scope.vars.len().to_string()
                                },
                            ))
                            .into_any_element()
                    }
                    Item::Var { id, depth } => {
                        let var = h.var(*id);
                        let label: SharedString = var.name.to_string().into();
                        let drag = self.drag_payload(*id, label.clone());
                        row.pl(px(4.0 + *depth as f32 * INDENT + 14.0))
                            .child(var_icon(var.kind, var.encoding, &theme))
                            .child(
                                div()
                                    .truncate()
                                    .when(shown.contains(id), |d| d.text_color(theme.blue))
                                    .child(label),
                            )
                            .child(width_badge(var.range, var.encoding, &theme))
                            .on_drag(drag, |d: &VarDrag, _, _, cx| cx.new(|_| DragPreview(d.label.clone())))
                            .into_any_element()
                    }
                    Item::Hit { hit } => {
                        let var = h.var(hit.var);
                        // Match indices count chars of the full path. Split it into
                        // the leaf name, shown first, and the muted scope path.
                        let name = var.display_name();
                        let scope = var.scope.map(|s| h.scope_path(s)).unwrap_or_default();
                        let name_start = if scope.is_empty() { 0 } else { scope.chars().count() + 1 };
                        let drag = self.drag_payload(hit.var, var.name.to_string().into());
                        row.pl(px(6.))
                            .child(var_icon(var.kind, var.encoding, &theme))
                            .child(div().flex_none().max_w(relative(0.7)).truncate().child(highlighted(
                                &name,
                                &hit.indices,
                                name_start,
                                theme.blue,
                            )))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(highlighted(&scope, &hit.indices, 0, theme.blue)),
                            )
                            .on_drag(drag, |d: &VarDrag, _, _, cx| cx.new(|_| DragPreview(d.label.clone())))
                            .into_any_element()
                    }
                }
            })
            .collect()
    }

    /// The project's decoders the search lets through: those whose name or
    /// kind holds the query, ignoring case.
    fn shown_decoders(&self, cx: &App) -> Vec<ProjectDecoder> {
        let query = self.query.trim().to_lowercase();
        self.doc
            .read(cx)
            .project_decoders()
            .into_iter()
            .filter(|d| {
                query.is_empty()
                    || d.spec.name.to_lowercase().contains(&query)
                    || kind_label(&d.spec).to_lowercase().contains(&query)
            })
            .collect()
    }

    fn pick_decoder(&mut self, name: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.selected = None;
        self.marked.clear();
        self.decoder_pick = Some(name);
        cx.notify();
    }

    /// Adds the project's decoder named `name` after its inputs, or shows
    /// the one the view has.
    fn add_decoder(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(d) = self
            .doc
            .read(cx)
            .project_decoders()
            .into_iter()
            .find(|d| d.spec.name == name)
        else {
            return;
        };
        if d.misfit.is_some() {
            return;
        }
        self.doc.update(cx, |doc, cx| {
            if d.in_view {
                doc.reveal_decoder(name);
            } else if let Err(e) = doc.add_decoder(d.spec, None, cx) {
                log::warn!("cannot add the project's decoder: {e:#}");
            }
            cx.notify();
        });
    }

    /// The decoders of the project file, under a header that folds them.
    /// Nothing without a project file that has decoders.
    fn render_decoders(&mut self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let all = self.doc.read(cx).project_decoders().len();
        if all == 0 {
            return None;
        }
        let decoders = self.shown_decoders(cx);
        let theme = cx.theme().clone();
        let open = self.decoders_open;
        let count = if decoders.len() == all {
            all.to_string()
        } else {
            format!("{} of {all}", decoders.len())
        };
        let header = h_flex()
            .id("decoders-header")
            .flex_none()
            .h(px(ROW_HEIGHT))
            .px_2()
            .gap_1p5()
            .items_center()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.muted_foreground)
            .cursor_pointer()
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.decoders_open = !this.decoders_open;
                cx.notify();
            }))
            .child(
                Icon::new(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .xsmall(),
            )
            .child("Decoders")
            .child(div().text_xs().font_weight(FontWeight::NORMAL).child("from weft.toml"))
            .child(div().ml_auto().font_weight(FontWeight::NORMAL).child(count));
        let rows = decoders.into_iter().enumerate().map(|(ix, d)| {
            let name: SharedString = d.spec.name.clone().into();
            let picked = self.decoder_pick.as_ref() == Some(&name);
            let fits = d.misfit.is_none();
            let tip: SharedString = match (&d.misfit, d.in_view) {
                (Some(why), _) => format!("Cannot decode this file: {why}").into(),
                (None, true) => "In the view. Double-click to show it.".into(),
                (None, false) => "Double-click or drag to add it.".into(),
            };
            let drag = (fits && !d.in_view).then(|| DecoderDrag {
                spec: d.spec.clone(),
                label: name.clone(),
            });
            let (pick_name, add_name, menu_name) = (name.clone(), name.clone(), name.clone());
            h_flex()
                .id(("decoder-item", ix))
                .h(px(ROW_HEIGHT))
                .w_full()
                .pl(px(6.))
                .pr_2()
                .gap_1p5()
                .items_center()
                .text_sm()
                .rounded(theme.radius)
                .when(picked, |r| r.bg(theme.list_active))
                .when(!picked, |r| r.hover(|s| s.bg(theme.list_hover)))
                .when(!fits, |r| r.opacity(0.5))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        this.pick_decoder(pick_name.clone(), window, cx);
                        if ev.click_count >= 2 {
                            this.add_decoder(&add_name, cx);
                        }
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        this.pick_decoder(menu_name.clone(), window, cx)
                    }),
                )
                .when_some(drag, |row, drag| {
                    row.on_drag(drag, |d: &DecoderDrag, _, _, cx| {
                        cx.new(|_| DragPreview(d.label.clone()))
                    })
                })
                .child(Icon::new(Lucide::Binary).xsmall().text_color(theme.cyan))
                .child(
                    div()
                        .truncate()
                        .when(d.in_view, |t| t.text_color(theme.blue))
                        .child(name),
                )
                .child(
                    div()
                        .ml_auto()
                        .flex_none()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(kind_label(&d.spec).to_string()),
                )
        });
        let panel = cx.entity();
        Some(
            v_flex()
                .flex_none()
                .max_h(relative(0.4))
                .border_t_1()
                .border_color(theme.sidebar_border)
                .child(header)
                .when(open, |section| {
                    section.child(
                        v_flex()
                            .id("decoder-list")
                            .min_h_0()
                            .overflow_y_scroll()
                            .px_1()
                            .pb_1()
                            .children(rows)
                            .context_menu(move |menu, _, cx| decoder_menu(menu, &panel, cx)),
                    )
                }),
        )
    }

    /// Drags the marked set when the row is part of it, otherwise just the row.
    fn drag_payload(&self, var: VarId, label: SharedString) -> VarDrag {
        if self.marked.contains(&var) && self.marked.len() > 1 {
            let vars: Vec<VarId> = self
                .items
                .iter()
                .filter_map(Item::var)
                .filter(|v| self.marked.contains(v))
                .collect();
            VarDrag::vars(vars.iter().copied(), format!("{} signals", vars.len()).into())
        } else {
            VarDrag::vars([var], label)
        }
    }
}

/// The context menu of a module or signal in the browser.
fn item_menu(menu: PopupMenu, panel: &Entity<HierarchyPanel>, cx: &App) -> PopupMenu {
    let this = panel.read(cx);
    let Some(item) = this.menu_item.and_then(|ix| this.items.get(ix)).cloned() else {
        return menu;
    };
    let h = &this.wave.hierarchy;
    let signals = |n: usize| {
        if n == 1 {
            "1 Signal".to_string()
        } else {
            format!("{} Signals", group_thousands(n))
        }
    };
    let (menu, path) =
        match item {
            Item::Scope { id, .. } => {
                let own = h.scope(id).vars.len();
                let below = h.vars_below(id).len();
                let mut menu = menu;
                if own > 0 {
                    let panel = panel.clone();
                    menu = menu.item(PopupMenuItem::new(format!("Add {}", signals(own))).on_click(
                        move |_, window, cx| panel.update(cx, |this, cx| this.add_scope(id, false, window, cx)),
                    ));
                }
                if below > own {
                    let panel = panel.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("Add {} Recursively", signals(below))).on_click(
                            move |_, window, cx| panel.update(cx, |this, cx| this.add_scope(id, true, window, cx)),
                        ),
                    );
                }
                if below == 0 {
                    menu = menu.item(PopupMenuItem::new("No Signals").disabled(true));
                }
                (menu, h.scope_path(id))
            }
            item => {
                let Some(var) = item.var() else {
                    return menu;
                };
                let marked = this.marked.len();
                let label = if marked > 1 && this.marked.contains(&var) {
                    format!("Add {} Selected Signals", group_thousands(marked))
                } else {
                    "Add Signal".to_string()
                };
                let panel = panel.clone();
                let menu = menu
                    .item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        panel.update(cx, |this, cx| this.add_marked(false, window, cx))
                    }));
                (menu, h.var_path(var))
            }
        };
    menu.separator().item(
        PopupMenuItem::new("Copy Path")
            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(path.clone()))),
    )
}

/// The context menu of a decoder in the list.
fn decoder_menu(menu: PopupMenu, panel: &Entity<HierarchyPanel>, cx: &App) -> PopupMenu {
    let this = panel.read(cx);
    let Some(name) = this.decoder_pick.clone() else {
        return menu;
    };
    let Some(d) = this
        .doc
        .read(cx)
        .project_decoders()
        .into_iter()
        .find(|d| d.spec.name == name.as_ref())
    else {
        return menu;
    };
    let panel = panel.clone();
    let add = move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
        panel.update(cx, |this, cx| this.add_decoder(&name, cx));
    };
    match (&d.misfit, d.in_view) {
        (Some(_), _) => menu.item(PopupMenuItem::new("Does Not Fit This File").disabled(true)),
        (None, true) => menu.item(PopupMenuItem::new("Show in View").on_click(add)),
        (None, false) => menu.item(PopupMenuItem::new("Add to View").on_click(add)),
    }
}

/// The kind a decoder list entry shows, as weft.toml names it.
fn kind_label(spec: &DecoderSpec) -> &str {
    if spec.is_program() {
        weft_core::derive::PROGRAM
    } else {
        &spec.kind
    }
}

fn var_icon(kind: VarKind, encoding: Encoding, theme: &gpui_kit::component::Theme) -> impl IntoElement {
    let (text, color) = match (kind, encoding) {
        (_, Encoding::Event) => ("e", theme.magenta),
        (_, Encoding::Real) => ("r", theme.cyan),
        (_, Encoding::String) => ("s", theme.yellow),
        (VarKind::Parameter, _) => ("p", theme.muted_foreground),
        (_, Encoding::Bits(1)) => ("1", theme.green),
        _ => ("n", theme.green),
    };
    div()
        .flex_none()
        .w(px(14.))
        .h(px(14.))
        .rounded(px(3.))
        .bg(color.opacity(0.18))
        .text_color(color)
        .text_size(px(9.))
        .font_weight(FontWeight::BOLD)
        .flex()
        .items_center()
        .justify_center()
        .child(text)
}

fn width_badge(range: Option<(i64, i64)>, encoding: Encoding, theme: &gpui_kit::component::Theme) -> impl IntoElement {
    let text = match (range, encoding) {
        (Some((msb, lsb)), Encoding::Bits(w)) if w > 1 => format!("[{msb}:{lsb}]"),
        (None, Encoding::Bits(w)) if w > 1 => format!("{w} bits"),
        (_, Encoding::Real) => "real".to_string(),
        (_, Encoding::String) => "string".to_string(),
        _ => String::new(),
    };
    div()
        .ml_auto()
        .flex_none()
        .text_xs()
        .text_color(theme.muted_foreground)
        .child(text)
}

/// Renders `text` with matched chars in the accent color. `offset` is the
/// char index of `text` within the string the indices refer to.
fn highlighted(text: &str, indices: &[u32], offset: usize, accent: Hsla) -> impl IntoElement {
    let mut highlights = Vec::new();
    let mut byte_ix = 0;
    let set: HashSet<u32> = indices.iter().copied().collect();
    for (char_ix, c) in text.chars().enumerate() {
        let len = c.len_utf8();
        if set.contains(&((char_ix + offset) as u32)) {
            highlights.push((
                byte_ix..byte_ix + len,
                HighlightStyle {
                    color: Some(accent),
                    font_weight: Some(FontWeight::SEMIBOLD),
                    ..Default::default()
                },
            ));
        }
        byte_ix += len;
    }
    StyledText::new(SharedString::from(text.to_string())).with_highlights(highlights)
}

impl Focusable for HierarchyPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for HierarchyPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let count = self.items.len();
        let footer: SharedString = if self.query.trim().is_empty() {
            format!(
                "{} signals in {} scopes",
                self.wave.hierarchy.var_count(),
                self.wave.hierarchy.scope_count()
            )
            .into()
        } else if self.searching {
            "Searching...".into()
        } else if count >= MAX_RESULTS {
            format!("First {MAX_RESULTS} matches").into()
        } else {
            format!("{count} matches").into()
        };
        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.sidebar_border)
            .key_context(HIERARCHY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &AddSelectedSignals, window, cx| this.add_marked(false, window, cx)))
            .on_action(cx.listener(|this, _: &AddSelectedRecursive, window, cx| this.add_marked(true, window, cx)))
            .on_action(cx.listener(|this, _: &FocusWaves, window, cx| this.leave_search(window, cx)))
            .on_action(cx.listener(|this, _: &TreeUp, _, cx| this.move_selection(-1, cx)))
            .on_action(cx.listener(|this, _: &TreeDown, _, cx| this.move_selection(1, cx)))
            .on_action(cx.listener(|this, _: &TreeCollapse, _, cx| this.expand_selected(false, cx)))
            .on_action(cx.listener(|this, _: &TreeExpand, _, cx| this.expand_selected(true, cx)))
            .child(
                div().p_2().child(
                    Input::new(&self.input)
                        .small()
                        .prefix(Icon::new(IconName::Search).small())
                        .cleanable(true),
                ),
            )
            .child(
                div()
                    .id("hierarchy-body")
                    .flex_1()
                    .min_h_0()
                    .px_1()
                    .child(
                        uniform_list("hierarchy-items", count, cx.processor(Self::render_items))
                            .track_scroll(&self.scroll)
                            .size_full(),
                    )
                    .context_menu({
                        let panel = cx.entity();
                        move |menu, _, cx| item_menu(menu, &panel, cx)
                    }),
            )
            .children(self.render_decoders(cx))
            .child(
                h_flex()
                    .px_3()
                    .h(px(24.))
                    .items_center()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .border_t_1()
                    .border_color(theme.sidebar_border)
                    .child(footer),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use weft_core::{OpenOptions, Progress, Waveform};

    use super::scope_outline;
    use crate::document::OutlineItem;

    #[test]
    fn modules_become_nested_groups() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/weft-core/tests/data/basic.vcd");
        let wave = Waveform::open(&path, &OpenOptions::default(), &Progress::new()).unwrap();
        let h = &wave.hierarchy;
        let top = h.top_scopes()[0];
        let show = |items: Vec<(u8, OutlineItem)>| -> Vec<String> {
            items
                .into_iter()
                .map(|(depth, item)| {
                    let name = match item {
                        OutlineItem::Group(name) => format!("[{name}]"),
                        OutlineItem::Var(v) => h.var(v).name.to_string(),
                        OutlineItem::Bit(v, i) => weft_core::bit::path(&h.var(v).name, i),
                    };
                    format!("{}{name}", "  ".repeat(depth as usize))
                })
                .collect()
        };
        assert_eq!(
            show(scope_outline(h, top, false)),
            ["[top]", "  clk", "  count", "  bus", "  temp", "  tick"]
        );
        let nested = show(scope_outline(h, top, true));
        assert_eq!(nested[6..], ["  [cpu]", "    pc", "    clk", "    wide"]);
        // A submodule added alone is a top level group of its own.
        let cpu = h.scope(top).scopes[0];
        assert_eq!(show(scope_outline(h, cpu, false))[0], "[cpu]");
    }
}
