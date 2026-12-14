//! Actions and their default key bindings.

use std::path::PathBuf;

use gpui_kit::{Action, App, KeyBinding, actions};

actions!(
    weft,
    [
        Quit,
        Hide,
        HideOthers,
        ShowAll,
        Minimize,
        Zoom,
        ShowControls,
        InstallCommandLineTool,
        About,
        CheckForUpdates,
        Open,
        Reload,
        SaveView,
        SaveViewAs,
        LoadValueMap,
        LoadValueFilter,
        AddDecoder,
        FolderTrust,
        CloseFile,
        OpenPreferences,
        ToggleTheme,
        ZoomIn,
        ZoomOut,
        ZoomFit,
        PrevEdge,
        NextEdge,
        PrevRisingEdge,
        NextRisingEdge,
        PrevFallingEdge,
        NextFallingEdge,
        GoToTime,
        FindValue,
        FindNextValue,
        FindPrevValue,
        CursorStart,
        CursorEnd,
        AddMarker,
        PrevMarker,
        NextMarker,
        ClearMarkers,
        SetBaseline,
        ClearBaseline,
        RemoveSelected,
        RemoveSelectedBackward,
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
        GroupSelected,
        Ungroup,
        CollapseAllGroups,
        ExpandAllGroups,
        ExpandBits,
        CollapseBits,
        TimeShift,
        ShowMarkers,
        ToggleSidebar,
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

/// A shortcut on the main modifier: cmd on macOS, ctrl elsewhere. gpui's
/// `secondary-` does the same but needs an OS that `KeyBinding::new` lacks.
macro_rules! primary {
    ($keys:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd-", $keys)
        } else {
            concat!("ctrl-", $keys)
        }
    };
}
pub(crate) use primary;

pub const WORKSPACE_CONTEXT: &str = "Workspace";
pub const WAVES_CONTEXT: &str = "WaveView";
pub const HIERARCHY_CONTEXT: &str = "Hierarchy";
pub const PREFERENCES_CONTEXT: &str = "Preferences";
pub const ABOUT_CONTEXT: &str = "About";
pub const CONTROLS_CONTEXT: &str = "Controls";

pub fn bind_keys(cx: &mut App) {
    let waves = Some(WAVES_CONTEXT);
    let tree = Some(HIERARCHY_CONTEXT);
    let workspace = Some(WORKSPACE_CONTEXT);
    cx.bind_keys([
        KeyBinding::new(primary!("q"), Quit, None),
        KeyBinding::new(primary!("o"), Open, None),
        KeyBinding::new(primary!("r"), Reload, None),
        KeyBinding::new(primary!("s"), SaveView, None),
        KeyBinding::new(primary!("shift-s"), SaveViewAs, None),
        KeyBinding::new(primary!("w"), CloseFile, None),
        KeyBinding::new(primary!("w"), CloseWindow, Some(PREFERENCES_CONTEXT)),
        KeyBinding::new(primary!("w"), CloseWindow, Some(ABOUT_CONTEXT)),
        KeyBinding::new("escape", CloseWindow, Some(ABOUT_CONTEXT)),
        KeyBinding::new(primary!("w"), CloseWindow, Some(CONTROLS_CONTEXT)),
        KeyBinding::new("escape", CloseWindow, Some(CONTROLS_CONTEXT)),
        KeyBinding::new(primary!(","), OpenPreferences, None),
        // Bound in the main window's context, not globally: a binding with
        // no context counts as the deepest one and would win over a text
        // field's own undo.
        KeyBinding::new(primary!("z"), Undo, workspace),
        KeyBinding::new(primary!("shift-z"), Redo, workspace),
        KeyBinding::new(primary!("f"), FocusSearch, None),
        KeyBinding::new(primary!("shift-f"), FindValue, None),
        KeyBinding::new(primary!("b"), ToggleSidebar, None),
        KeyBinding::new(primary!("="), ZoomIn, None),
        KeyBinding::new(primary!("-"), ZoomOut, None),
        KeyBinding::new(primary!("0"), ZoomFit, None),
        KeyBinding::new("=", ZoomIn, waves),
        KeyBinding::new("+", ZoomIn, waves),
        KeyBinding::new("-", ZoomOut, waves),
        KeyBinding::new("f", ZoomFit, waves),
        KeyBinding::new("left", PrevEdge, waves),
        KeyBinding::new("right", NextEdge, waves),
        KeyBinding::new("shift-left", PrevRisingEdge, waves),
        KeyBinding::new("shift-right", NextRisingEdge, waves),
        KeyBinding::new("alt-left", PrevFallingEdge, waves),
        KeyBinding::new("alt-right", NextFallingEdge, waves),
        KeyBinding::new("n", FindNextValue, waves),
        KeyBinding::new("shift-n", FindPrevValue, waves),
        KeyBinding::new("home", CursorStart, waves),
        KeyBinding::new("end", CursorEnd, waves),
        KeyBinding::new("m", AddMarker, waves),
        KeyBinding::new("shift-m", ShowMarkers, waves),
        KeyBinding::new("[", PrevMarker, waves),
        KeyBinding::new("]", NextMarker, waves),
        KeyBinding::new("b", SetBaseline, waves),
        KeyBinding::new("escape", ClearBaseline, waves),
        // Both remove the selected rows. Backspace then selects the row above
        // them, Delete the row below.
        KeyBinding::new("backspace", RemoveSelectedBackward, waves),
        KeyBinding::new("delete", RemoveSelected, waves),
        KeyBinding::new(primary!("a"), SelectAllRows, waves),
        KeyBinding::new("up", SelectPrevRow, waves),
        KeyBinding::new("down", SelectNextRow, waves),
        KeyBinding::new("shift-up", ExtendPrevRow, waves),
        KeyBinding::new("shift-down", ExtendNextRow, waves),
        KeyBinding::new("alt-up", MoveRowsUp, waves),
        KeyBinding::new("alt-down", MoveRowsDown, waves),
        // Plain G, as Cmd-G is Find Next on macOS and Ctrl-G Go to Time elsewhere.
        KeyBinding::new("g", GroupSelected, waves),
        KeyBinding::new("shift-g", Ungroup, waves),
        KeyBinding::new("/", FocusSearch, waves),
        KeyBinding::new("enter", AddSelectedSignals, tree),
        KeyBinding::new("shift-enter", AddSelectedRecursive, tree),
        KeyBinding::new("up", TreeUp, tree),
        KeyBinding::new("down", TreeDown, tree),
        KeyBinding::new("right", TreeExpand, tree),
        KeyBinding::new("left", TreeCollapse, tree),
        KeyBinding::new("escape", FocusWaves, tree),
    ]);
    if cfg!(target_os = "macos") {
        // As in Mac apps: Cmd-G finds the next match, Cmd-L goes to a line.
        cx.bind_keys([
            KeyBinding::new("cmd-g", FindNextValue, None),
            KeyBinding::new("cmd-shift-g", FindPrevValue, None),
            KeyBinding::new("cmd-l", GoToTime, None),
            KeyBinding::new("cmd-h", Hide, None),
            KeyBinding::new("cmd-alt-h", HideOthers, None),
            KeyBinding::new("cmd-m", Minimize, None),
        ]);
    } else {
        // As in Windows and Linux editors: F3 finds the next match.
        cx.bind_keys([
            KeyBinding::new("ctrl-g", GoToTime, None),
            KeyBinding::new("f3", FindNextValue, None),
            KeyBinding::new("shift-f3", FindPrevValue, None),
            // The usual second redo key on Windows and Linux.
            KeyBinding::new("ctrl-y", Redo, workspace),
        ]);
    }
}
