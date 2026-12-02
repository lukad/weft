//! The native menu bar.

use gpui_kit::{App, Menu, MenuItem, SystemMenuType};

use crate::actions::*;
use crate::settings::Store;
use crate::workspace::file_name;

pub fn set(cx: &mut App) {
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

    cx.set_menus(vec![
        Menu::new("Weft").items([
            MenuItem::action("Settings...", OpenPreferences),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Quit Weft", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("Open...", Open),
            MenuItem::submenu(Menu::new("Open Recent").items(recent_items)),
            MenuItem::separator(),
            MenuItem::action("Reload", Reload),
            MenuItem::separator(),
            MenuItem::action("Save View", SaveView),
            MenuItem::action("Save View As...", SaveViewAs),
            MenuItem::separator(),
            MenuItem::action("Close", CloseFile),
        ]),
        Menu::new("Edit").items([MenuItem::action("Undo", Undo), MenuItem::action("Redo", Redo)]),
        Menu::new("View").items([
            MenuItem::action("Zoom In", ZoomIn),
            MenuItem::action("Zoom Out", ZoomOut),
            MenuItem::action("Zoom to Fit", ZoomFit),
            MenuItem::separator(),
            MenuItem::action("Find Signal", FocusSearch),
            MenuItem::separator(),
            MenuItem::action("Toggle Light and Dark", ToggleTheme),
        ]),
        Menu::new("Navigate").items([
            MenuItem::action("Previous Edge", PrevEdge),
            MenuItem::action("Next Edge", NextEdge),
            MenuItem::separator(),
            MenuItem::action("Go to Start", CursorStart),
            MenuItem::action("Go to End", CursorEnd),
            MenuItem::separator(),
            MenuItem::action("Add Marker at Cursor", AddMarker),
            MenuItem::action("Previous Marker", PrevMarker),
            MenuItem::action("Next Marker", NextMarker),
            MenuItem::action("Show Markers", ShowMarkers),
            MenuItem::action("Remove All Markers", ClearMarkers),
        ]),
        Menu::new("Signal").items([
            MenuItem::action("Add Selected Signals", AddSelectedSignals),
            MenuItem::action("Add Selected with Submodules", AddSelectedRecursive),
            MenuItem::action("Select All Rows", SelectAllRows),
            MenuItem::separator(),
            MenuItem::action("Move Up", MoveRowsUp),
            MenuItem::action("Move Down", MoveRowsDown),
            MenuItem::separator(),
            MenuItem::action("Remove Selected Rows", RemoveSelected),
        ]),
        Menu::new("Window").items([]),
    ]);
}
