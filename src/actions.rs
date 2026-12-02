//! Actions and their default key bindings.

use std::path::PathBuf;

use gpui_kit::{Action, App, KeyBinding, actions};

actions!(
    weft,
    [
        Quit,
        Open,
        Reload,
        SaveView,
        SaveViewAs,
        CloseFile,
        OpenPreferences,
        ToggleTheme,
        ZoomIn,
        ZoomOut,
        ZoomFit,
        PrevEdge,
        NextEdge,
        CursorStart,
        CursorEnd,
        AddMarker,
        PrevMarker,
        NextMarker,
        ClearMarkers,
        RemoveSelected,
        SelectAllRows,
        FocusSearch,
        FocusWaves,
        AddSelectedSignals,
        AddSelectedRecursive,
        ClearRecent,
        TreeUp,
        TreeDown,
        TreeExpand,
        TreeCollapse,
        SelectPrevRow,
        SelectNextRow,
        ExtendPrevRow,
        ExtendNextRow,
        MoveRowsUp,
        MoveRowsDown,
        ShowMarkers,
        CloseWindow,
        Undo,
        Redo,
    ]
);

/// Opens a specific file, used by Open Recent.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = weft, no_json)]
pub struct OpenPath {
    pub path: PathBuf,
}

pub const WORKSPACE_CONTEXT: &str = "Workspace";
pub const WAVES_CONTEXT: &str = "WaveView";
pub const HIERARCHY_CONTEXT: &str = "Hierarchy";
pub const PREFERENCES_CONTEXT: &str = "Preferences";

pub fn bind_keys(cx: &mut App) {
    let waves = Some(WAVES_CONTEXT);
    let tree = Some(HIERARCHY_CONTEXT);
    let workspace = Some(WORKSPACE_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-o", Open, None),
        KeyBinding::new("cmd-r", Reload, None),
        KeyBinding::new("cmd-s", SaveView, None),
        KeyBinding::new("cmd-shift-s", SaveViewAs, None),
        KeyBinding::new("cmd-w", CloseFile, None),
        KeyBinding::new("cmd-w", CloseWindow, Some(PREFERENCES_CONTEXT)),
        KeyBinding::new("cmd-,", OpenPreferences, None),
        // Bound in the main window's context, not globally: a binding with
        // no context counts as the deepest one and would win over a text
        // field's own undo.
        KeyBinding::new("cmd-z", Undo, workspace),
        KeyBinding::new("cmd-shift-z", Redo, workspace),
        KeyBinding::new("cmd-f", FocusSearch, None),
        KeyBinding::new("cmd-=", ZoomIn, None),
        KeyBinding::new("cmd--", ZoomOut, None),
        KeyBinding::new("cmd-0", ZoomFit, None),
        KeyBinding::new("=", ZoomIn, waves),
        KeyBinding::new("+", ZoomIn, waves),
        KeyBinding::new("-", ZoomOut, waves),
        KeyBinding::new("f", ZoomFit, waves),
        KeyBinding::new("left", PrevEdge, waves),
        KeyBinding::new("right", NextEdge, waves),
        KeyBinding::new("home", CursorStart, waves),
        KeyBinding::new("end", CursorEnd, waves),
        KeyBinding::new("m", AddMarker, waves),
        KeyBinding::new("shift-m", ShowMarkers, waves),
        KeyBinding::new("[", PrevMarker, waves),
        KeyBinding::new("]", NextMarker, waves),
        KeyBinding::new("backspace", RemoveSelected, waves),
        KeyBinding::new("delete", RemoveSelected, waves),
        KeyBinding::new("cmd-a", SelectAllRows, waves),
        KeyBinding::new("up", SelectPrevRow, waves),
        KeyBinding::new("down", SelectNextRow, waves),
        KeyBinding::new("shift-up", ExtendPrevRow, waves),
        KeyBinding::new("shift-down", ExtendNextRow, waves),
        KeyBinding::new("alt-up", MoveRowsUp, waves),
        KeyBinding::new("alt-down", MoveRowsDown, waves),
        KeyBinding::new("/", FocusSearch, waves),
        KeyBinding::new("enter", AddSelectedSignals, tree),
        KeyBinding::new("shift-enter", AddSelectedRecursive, tree),
        KeyBinding::new("up", TreeUp, tree),
        KeyBinding::new("down", TreeDown, tree),
        KeyBinding::new("right", TreeExpand, tree),
        KeyBinding::new("left", TreeCollapse, tree),
        KeyBinding::new("escape", FocusWaves, tree),
    ]);
}
