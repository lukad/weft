//! The menus: the system menu bar on macOS, and the same menus in the
//! window's title bar on Windows and Linux, which have no global one.

use gpui_kit::component::GlobalState;
use gpui_kit::component::menu::AppMenuBar;
use gpui_kit::{App, Entity, Global, Menu, MenuItem, SystemMenuType, WeakEntity};

use crate::actions::*;
use crate::settings::Store;
use crate::workspace::file_name;

/// Whether the menus live in the window rather than the system menu bar.
pub const IN_WINDOW: bool = cfg!(not(target_os = "macos"));

/// The in-window menu bar, so `set` can refresh it.
struct MenuBar(WeakEntity<AppMenuBar>);

impl Global for MenuBar {}

/// Creates the in-window menu bar on platforms that need one.
pub fn menu_bar(cx: &mut App) -> Option<Entity<AppMenuBar>> {
    if !IN_WINDOW {
        return None;
    }
    let bar = AppMenuBar::new(cx);
    cx.set_global(MenuBar(bar.downgrade()));
    Some(bar)
}

/// Sets the menus, or refreshes them after the recent files changed.
pub fn set(cx: &mut App) {
    let menus = menus(cx);
    if IN_WINDOW {
        GlobalState::global_mut(cx).set_app_menus(menus.into_iter().map(Menu::owned).collect());
        if let Some(bar) = cx.try_global::<MenuBar>().and_then(|b| b.0.upgrade()) {
            bar.update(cx, |bar, cx| bar.reload(cx));
        }
    } else {
        cx.set_menus(menus);
    }
}

fn menus(cx: &App) -> Vec<Menu> {
    let recent: Vec<MenuItem> = Store::global(cx)
        .state
        .recent
        .iter()
        .map(|p| MenuItem::action(file_name(p), OpenPath { path: p.clone() }))
        .collect();
    let mut recent_items = recent;
    if !recent_items.is_empty() {
        recent_items.push(MenuItem::separator());
    }
    recent_items.push(MenuItem::action("Clear Menu", ClearRecent));

    let mut file = vec![
        MenuItem::action("New Window", NewWindow),
        MenuItem::action("Open...", Open),
        MenuItem::submenu(Menu::new("Open Recent").items(recent_items)),
        MenuItem::separator(),
        MenuItem::action("Reload", Reload),
        MenuItem::separator(),
        MenuItem::action("Save View", SaveView),
        MenuItem::action("Save View As...", SaveViewAs),
        MenuItem::action("Export Image...", ExportImage),
        MenuItem::separator(),
        MenuItem::action("Load Value Map...", LoadValueMap),
        MenuItem::action("Load Value Filter...", LoadValueFilter),
        MenuItem::action("Folder Trust...", FolderTrust),
        MenuItem::separator(),
        MenuItem::action("Close Window", CloseWindow),
        MenuItem::action("Close File", CloseFile),
    ];
    let mut menus = Vec::new();
    if IN_WINDOW {
        // Without an app menu, settings and quitting go to the end of File.
        let quit = if cfg!(windows) { "Exit" } else { "Quit" };
        file.extend([
            MenuItem::separator(),
            MenuItem::action("Settings...", OpenPreferences),
            MenuItem::separator(),
            MenuItem::action(quit, Quit),
        ]);
    } else {
        let mut app = vec![
            MenuItem::action("About Weft", About),
            MenuItem::action("Check for Updates...", CheckForUpdates),
        ];
        // Only an app bundle has a binary for the link to point at.
        #[cfg(target_os = "macos")]
        if crate::command_line::binary().is_some() {
            app.push(MenuItem::action("Install Command Line Tool...", InstallCommandLineTool));
        }
        app.extend([
            MenuItem::separator(),
            MenuItem::action("Settings...", OpenPreferences),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide Weft", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit Weft", Quit),
        ]);
        menus.push(Menu::new("Weft").items(app));
    }
    menus.extend([
        Menu::new("File").items(file),
        Menu::new("Edit").items([MenuItem::action("Undo", Undo), MenuItem::action("Redo", Redo)]),
        Menu::new("View").items([
            MenuItem::action("Zoom In", ZoomIn),
            MenuItem::action("Zoom Out", ZoomOut),
            MenuItem::action("Zoom to Fit", ZoomFit),
            MenuItem::separator(),
            MenuItem::action("Find Signal", FocusSearch),
            MenuItem::action("Toggle Signal Browser", ToggleSidebar),
            MenuItem::separator(),
            MenuItem::action("Switch Appearance", ToggleTheme),
        ]),
        Menu::new("Navigate").items([
            MenuItem::action("Previous Edge", PrevEdge),
            MenuItem::action("Next Edge", NextEdge),
            MenuItem::action("Previous Rising Edge", PrevRisingEdge),
            MenuItem::action("Next Rising Edge", NextRisingEdge),
            MenuItem::action("Previous Falling Edge", PrevFallingEdge),
            MenuItem::action("Next Falling Edge", NextFallingEdge),
            MenuItem::separator(),
            MenuItem::action("Find Value...", FindValue),
            MenuItem::action("Find Next Value", FindNextValue),
            MenuItem::action("Find Previous Value", FindPrevValue),
            MenuItem::separator(),
            MenuItem::action("Go to Time...", GoToTime),
            MenuItem::action("Go to Start", CursorStart),
            MenuItem::action("Go to End", CursorEnd),
            MenuItem::separator(),
            MenuItem::action("Add Marker at Cursor", AddMarker),
            MenuItem::action("Previous Marker", PrevMarker),
            MenuItem::action("Next Marker", NextMarker),
            MenuItem::action("Show Markers", ShowMarkers),
            MenuItem::action("Remove All Markers", ClearMarkers),
            MenuItem::separator(),
            MenuItem::action("Set Baseline at Cursor", SetBaseline),
            MenuItem::action("Clear Baseline", ClearBaseline),
        ]),
        Menu::new("Signal").items([
            MenuItem::action("Add Selected Signals", AddSelectedSignals),
            MenuItem::action("Add Selected Recursively", AddSelectedRecursive),
            MenuItem::action("Select All Rows", SelectAllRows),
            MenuItem::separator(),
            MenuItem::action("Move Up", MoveRowsUp),
            MenuItem::action("Move Down", MoveRowsDown),
            MenuItem::separator(),
            MenuItem::action("Group Selected Rows", GroupSelected),
            MenuItem::action("Ungroup", Ungroup),
            MenuItem::action("Collapse All Groups", CollapseAllGroups),
            MenuItem::action("Expand All Groups", ExpandAllGroups),
            MenuItem::separator(),
            MenuItem::action("Expand Bits", ExpandBits),
            MenuItem::action("Collapse Bits", CollapseBits),
            MenuItem::action("Slice Bus...", SliceBus),
            MenuItem::action("Time Shift...", TimeShift),
            MenuItem::separator(),
            MenuItem::action("Add Decoder...", AddDecoder),
            MenuItem::separator(),
            MenuItem::action("Remove Selected Rows", RemoveSelected),
        ]),
    ]);
    if IN_WINDOW {
        menus.push(Menu::new("Help").items([
            MenuItem::action("Controls", ShowControls),
            MenuItem::separator(),
            MenuItem::action("Check for Updates...", CheckForUpdates),
            MenuItem::separator(),
            MenuItem::action("About Weft", About),
        ]));
    } else {
        // macOS lists the open windows under these.
        menus.push(Menu::new("Window").items([MenuItem::action("Minimize", Minimize), MenuItem::action("Zoom", Zoom)]));
        menus.push(Menu::new("Help").items([MenuItem::action("Controls", ShowControls)]));
    }
    menus
}
