# Changelog

All notable changes to Weft are listed here. `cargo xtask release` writes each
release from the [Conventional Commits](https://www.conventionalcommits.org)
since the one before.

<!-- changelog -->

## [v0.5.2](https://github.com/lukad/weft/compare/v0.5.1...v0.5.2) (2026-12-30)

### Bug Fixes

* reload a file that changes while it first loads

## [v0.5.1](https://github.com/lukad/weft/compare/v0.5.0...v0.5.1) (2026-12-14)

No user-facing changes.

## [v0.5.0](https://github.com/lukad/weft/compare/v0.4.1...v0.5.0) (2026-12-14)

### Breaking Changes

* give the launch flags the command names and no window its own exit code
* open many windows in one weft

### Features

* add hide, minimize, zoom and documentation menu items
* install the weft command from the app menu on macOS
* add the weft command to PATH in the windows installer
* show every key and mouse control in a help window
* forget remembered views of waveforms that are gone
* slice a bus into a row of its own
* save, close and quit from the command line
* export the view as an svg or png image
* open gzipped vcd and ghw files

### Bug Fixes

* name the toolbar buttons for screen readers
* cli: report a mistyped command instead of opening it as a file
* tell same-named rows apart by their scopes
* name the marker list's rename and remove buttons

### Improvements

* go back to match system with the appearance button
* write view times in the unit of the ruler

## [v0.4.1](https://github.com/lukad/weft/compare/v0.4.0...v0.4.1) (2026-12-10)

### Bug Fixes

* find array elements by their index

## [v0.4.0](https://github.com/lukad/weft/compare/v0.3.1...v0.4.0) (2026-12-09)

### Features

* update weft from github releases

## [v0.3.1](https://github.com/lukad/weft/compare/v0.3.0...v0.3.1) (2026-12-08)

### Bug Fixes

* give focus back to the waves when a dialog's restore target is gone
* leave the signal search with escape
* select the row above after backspace and the row below after delete

## [v0.3.0](https://github.com/lukad/weft/compare/v0.2.0...v0.3.0) (2026-12-08)

### Features

* add an about window
* cli: read signals, values, rows and the cursor from a window
* find values, jump to rising and falling edges, and go to a time
* add a signed radix for value filters
* expand a vector into rows for its bits
* import GTKWave save files
* import vectors combined from single bits
* remember a located dump file and add single bits from the command line
* shift rows in time

## [v0.2.0](https://github.com/lukad/weft/compare/v0.1.3...v0.2.0) (2026-12-07)

### Features

* set, move and clear the baseline
* name bus values with value map files
* name bus values with value filter programs
* read value maps and filters from a weft.toml project file
* decode uart, spi, i2c and valid/ready buses, and run decoder programs
* read negative keys in value maps

### Bug Fixes

* cli: warn when a time is outside the file
* check a remote view's programs against the view's folder
* keep a remembered view's programs behind its view file's trust
* look for weft.toml only in folders above the waveform
* trust no folder whose real path cannot be found
* stop filters and decoder programs that write endless lines
* run decoder programs on threads of their own
* make enter keep restricted mode and offer no wide parent folder
* stop what filters and decoder programs leave running
* decode: only count clock edges from a known level
* decode: read i2c lines that change at the same time in order
* decode: show a uart frame the end of the file cuts short
* decode: read a released uart line as idle
* decode: offer 1.5 stop bits for uart
* decode: keep the derived value index small for wide values
* keep scope brackets when matching exact signal paths
* keep project decoders following weft.toml through undo
* save view programs so other machines find them
* undo no longer brings back removed rows of a decoder program
* drop a decoder's envelope builds when it runs again
* show value map and filter names on rows in binary
* start weft in the background when run from a terminal

### Performance Improvements

* load fst and ghw in place and keep the vcd snapshot to the load

### Improvements

* cli: describe arguments in help and reword window errors
* reword menu, settings and status bar labels
* drop the app name from the title bar beside the menus

## [v0.1.3](https://github.com/lukad/weft/compare/v0.1.2...v0.1.3) (2026-12-03)

### Bug Fixes

* linux: use the new app id in the AppImage desktop entry

## [v0.1.2](https://github.com/lukad/weft/compare/v0.1.1...v0.1.2) (2026-12-03)

### Bug Fixes

* linux: show the window icon when running from the AppImage

## [v0.1.1](https://github.com/lukad/weft/compare/v0.1.0...v0.1.1) (2026-12-03)

### Improvements

* move the signal browser toggle to the status bar and flatten the title bar

## [v0.1.0](https://github.com/lukad/weft/releases/tag/v0.1.0) (2026-12-02)

Initial release.
