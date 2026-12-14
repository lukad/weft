---
title: Socket protocol
description: The local socket every Weft window listens on, and its JSON commands.
---

Every Weft window listens on a local socket that only your user can open. The
[`weft` command](/docs/command-line/) talks to Weft through it, and so can a program in any language.

## Where the sockets are

Each window registers in a folder, with one entry per window, named `PID-N.sock` after the process id
and the window's number. On macOS and Linux the entry is the socket itself. On Windows it's a file
that holds the name of the window's named pipe.

On macOS Weft keeps running with no window open, and then registers as `PID-0`, which takes `open`
and `new_window` only.

| System | Folder |
| --- | --- |
| macOS | `~/Library/Caches/weft/instances` |
| Linux | `$XDG_RUNTIME_DIR/weft/instances`, or `~/.cache/weft/instances` |
| Windows | `%LOCALAPPDATA%\weft\instances` |

## Requests and replies

Each request and each reply is a single line of JSON:

```json title="Request"
{"id":1,"cmd":"add","paths":["top.cpu.pc"]}
```

```json title="Reply"
{"id":1,"ok":true,"count":1}
```

Times are tick counts or strings like `"1.5us"`. A string without a unit is a whole tick count, and a
time finer than the timescale goes to the nearest tick.

## Commands

| Command | Fields |
| --- | --- |
| `open` | `path`, `background`, `new_window` |
| `new_window` | `background` |
| `add` | `paths`, `recursive`, `all`, `map`, `filter` |
| `remove` | `paths` |
| `goto` | `time` |
| `zoom` | `start`, `end` |
| `zoom_fit` | |
| `marker` | `time`, `name` |
| `remove_markers` | `names`, `all` |
| `baseline` | `time`, left out to clear it |
| `reload` | |
| `view` | `path` |
| `save` | `path` |
| `export` | `path`, ending in `.png` or `.svg` |
| `close` | |
| `quit` | |
| `map` | `path`, `rows` |
| `filter` | `filter`, `rows` |
| `decode` | `decoder` |
| `hello` | describes the window |

A `remove` path ending in `/` removes a group and its rows, like `cpu/` or `core/cpu/`. `close` and
`quit` reply, then close the connection.

`open` with `new_window` opens the file in a new window of the same Weft, and answers once the file
is open there. The `new_window` command opens an empty window and answers with it in `instance`.

A filter is an object `{program, args, radix, name, signals}`. Only `program` is required, and it has
to be an absolute path.

## Reading commands

| Command | Fields | Answered in |
| --- | --- | --- |
| `signals` | `patterns`, `recursive` | `signals`, as `[{path, width}]` |
| `cursor` | | `time`, as `{ticks, text}` |
| `get` | `paths`, `time`, `radix` | `time`, and `values` as `[{path, value}]` |
| `rows` | | `rows` |
