//! The signal browser: a virtualized scope tree plus fuzzy search over full paths.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use weft_core::Waveform;
use weft_core::model::{Encoding, ScopeId, VarId, VarKind};
use weft_core::search::SearchHit;

use crate::actions::*;
use crate::document::{Document, DocumentEvent};

const ROW_HEIGHT: f32 = 24.0;
const INDENT: f32 = 14.0;
const MAX_RESULTS: usize = 5000;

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
    pub vars: Vec<VarId>,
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
    searching: bool,
    _search: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl HierarchyPanel {
    pub fn new(doc: Entity<Document>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search signals")
                .clean_on_escape()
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
                    self.add_marked(window, cx);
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
        match item {
            Item::Scope { id, .. } => {
                self.selected = Some(ix);
                if ev.click_count == 2 && ev.modifiers.alt {
                    let vars = self.wave.hierarchy.scope(id).vars.clone();
                    self.add_vars(vars, window, cx);
                } else {
                    self.toggle_scope(id, cx);
                }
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

    fn add_marked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut vars: Vec<VarId> = self
            .items
            .iter()
            .filter_map(Item::var)
            .filter(|v| self.marked.contains(v))
            .collect();
        if vars.is_empty()
            && let Some(item) = self.selected.and_then(|i| self.items.get(i))
        {
            match item {
                Item::Scope { id, .. } => vars = self.wave.hierarchy.scope(*id).vars.clone(),
                other => vars.extend(other.var()),
            }
        }
        self.add_vars(vars, window, cx);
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
        let shown: HashSet<VarId> = self.doc.read(cx).rows.iter().filter_map(|r| r.var).collect();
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
                    );
                match &item {
                    Item::Scope { id, depth } => {
                        let scope = h.scope(*id);
                        let open = self.expanded.contains(id);
                        let empty = scope.scopes.is_empty() && scope.vars.is_empty();
                        row.pl(px(4.0 + *depth as f32 * INDENT))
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

    /// Drags the marked set when the row is part of it, otherwise just the row.
    fn drag_payload(&self, var: VarId, label: SharedString) -> VarDrag {
        if self.marked.contains(&var) && self.marked.len() > 1 {
            let vars: Vec<VarId> = self
                .items
                .iter()
                .filter_map(Item::var)
                .filter(|v| self.marked.contains(v))
                .collect();
            VarDrag {
                label: format!("{} signals", vars.len()).into(),
                vars,
            }
        } else {
            VarDrag { vars: vec![var], label }
        }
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
            .on_action(cx.listener(|this, _: &AddSelectedSignals, window, cx| this.add_marked(window, cx)))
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
                div().flex_1().min_h_0().px_1().child(
                    uniform_list("hierarchy-items", count, cx.processor(Self::render_items))
                        .track_scroll(&self.scroll)
                        .size_full(),
                ),
            )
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
