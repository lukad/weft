---
title: Settings and files
description: What each setting does, and where Weft keeps settings, remembered views and other files.
---

:menu[Weft > Settings...] on macOS, or :menu[File > Settings...] on Windows and Linux, opens the
settings. :kbd[Cmd+,] or :kbd[Ctrl+,] does too. A change takes effect right away and is saved at once.

## Settings

| Setting | In `settings.toml` | Default | Does |
| --- | --- | --- | --- |
| Theme | `theme` | `"system"` | `"system"` follows the system's appearance, `"light"` and `"dark"` stay put. The appearance button in the toolbar switches it too |
| Row height | `row_height` | `26.0` | the height of a waveform row, from 18 to 48 points |
| Check for updates | `check_for_updates` | `true` | looks for a new version once a day and asks before installing it. Hidden for copies a package manager updates |
| Default radix | `default_radix` | `"hex"` | how a bus shows its values when you add it: `"bin"`, `"hex"`, `"oct"`, `"unsigned"`, `"signed"`, `"ascii"`, `"float"`, `"time"` or `"popcount"`. Each row's menu changes it later |
| Reload on change | `auto_reload` | `true` | reloads the file when the simulator writes it again, keeping the signals, zoom and markers |
| Restore view | `restore_views` | `true` | remembers each file's view and brings it back when you open the file again |
| Recent files | `recent_limit` | `12` | how many files :menu[File > Open Recent] lists, from 1 to 40 |

## Where the files are

| | macOS | Windows | Linux |
| --- | --- | --- | --- |
| Settings and state | `~/Library/Application Support/weft/` | `%APPDATA%\weft\` | `~/.config/weft/` |
| Remembered views | `~/Library/Application Support/weft/views/` | `%APPDATA%\weft\views\` | `~/.local/share/weft/views/` |
| Cache | `~/Library/Caches/weft/` | `%LOCALAPPDATA%\weft\` | `~/.cache/weft/` |

On Linux, `$XDG_CONFIG_HOME`, `$XDG_DATA_HOME` and `$XDG_CACHE_HOME` move these when they're set.

### settings.toml

The settings from the table above. You can edit the file by hand while Weft is closed. Weft reads it when
it starts, fills in what's missing with the defaults, and writes the whole file again when you change a
setting. If the file doesn't parse, Weft says so once and uses the defaults.

### state.toml

What Weft remembers that isn't a setting: the recent files, the window's size and place, the signal
browser's width and whether it's hidden, the folders you [trust](/docs/folder-trust/), the waveforms you
picked for view files that lost theirs, and when it last looked for an update. You can delete it while Weft is
closed to start fresh. :menu[File > Folder Trust...] takes back the trust of a folder.

### Remembered views

With :ui[Restore view] on, Weft saves the view of every file you open in the views folder: the rows and
their formats, groups, markers, the cursor, the baseline and the zoom. A view is named after the file
and a hash of its full path, like `cpu_tb-57fd68879b0298a6.weft`, so two `dump.vcd` files in different
folders each get their own. A file that moves to another folder starts with an empty view.

These are ordinary `.weft` files. When Weft starts, it deletes the views of files that are gone and
that it hasn't used for 90 days. The wait covers a simulation that rewrites its file and a drive
that's unplugged for a while. You can also clear the folder whenever you like.

### Saved views

:menu[File > Save View] writes the view to a `.weft` file of your choice, next to the waveform by
default. The file is TOML. It names the signals by their full paths, so it keeps working after the simulation runs
again. A waveform in the same folder as the view, or below it, is named by a relative path, so you can
move or share the folder that holds both. Open it like a waveform, pass it to `weft` [on the command line](/docs/command-line/), or check it
into the repository next to your testbench. [View files](/docs/view-files/) lists every field.

A view file can name programs, for [value filters](/docs/value-filters/) and
[decoders](/docs/decoder-programs/). Weft only runs them from folders you trust.

### Cache

The cache folder holds `snapshots`, where Weft copies a VCD file while it loads it, so a simulator
that rewrites the file at that moment can't crash Weft. The copy is gone once the file is loaded, and
Weft clears any left behind when it starts. The `instances` folder lets the
[`weft` command](/docs/command-line/) find the open windows. On Linux it is in `$XDG_RUNTIME_DIR` when
that is set. Everything here is safe to delete while Weft is
closed.
