---
title: Controls
description: Every keyboard shortcut and mouse gesture in Weft.
---

On Windows and Linux, press :kbd[Ctrl] where this page says :kbd[Cmd]. :kbd[Alt] is :kbd[Option] on
macOS. :menu[Help > Controls] lists them in Weft too.

## In the waveform area

The waveform area is the ruler and the waves under it, with the signal names and values to their left.

| Mouse | Does |
| --- | --- |
| Click or drag in the waves | places the cursor |
| :kbd[Shift]-click | moves the [baseline](#cursor-baseline-and-markers) there. On the baseline, removes it |
| Drag across the ruler | zooms to the time range you dragged over |
| Drag a marker or the baseline on the ruler | moves it |
| Scroll up and down | scrolls the rows |
| Scroll sideways, or :kbd[Shift] and scroll | pans through time |
| :kbd[Cmd] or :kbd[Ctrl] and scroll, or pinch | zooms around the pointer |
| Middle-drag | pans through time |

A trackpad swipe keeps doing what it started with until you lift your fingers, so a slightly diagonal
swipe doesn't wobble between scrolling and panning.

| Mouse on a signal name | Does |
| --- | --- |
| Click | selects the row |
| :kbd[Shift]-click | selects every row from the last one you clicked |
| :kbd[Cmd]-click | adds the row to the selection, or takes it out |
| Drag | moves the selected rows, into a group or out of one |
| Double-click a group | collapses or expands it, the same as its arrow |
| Right-click | the row's menu: rename, group, formats, bits, time shift, decoders and copying |
| Drag the line between two columns | makes the names or values column wider or narrower |

| Keys | Does |
| --- | --- |
| :kbd[Up], :kbd[Down] | selects the row above or below |
| :kbd[Shift+Up], :kbd[Shift+Down] | extends the selection up or down |
| :kbd[Alt+Up], :kbd[Alt+Down] | moves the selected rows up or down |
| :kbd[Cmd+A] | selects every row |
| :kbd[Backspace], :kbd[Delete] | removes the selected rows. :kbd[Backspace] then selects the row above, :kbd[Delete] the row below |
| :kbd[G], :kbd[Shift+G] | groups the selected rows, or ungroups them |
| :kbd[=] or :kbd[+], :kbd[-] | zooms in or out, around the cursor when it is on screen |
| :kbd[F] | zooms to fit the whole file |
| :kbd[M] | adds a marker at the cursor |
| :kbd[Shift+M] | shows the list of markers |
| :kbd[B] | sets the baseline at the cursor |
| :kbd[Escape] | clears the baseline |
| :kbd[/] | jumps to the signal search |

The keys that move the cursor through changes, edges, values and markers are on
[Navigation](/docs/navigate/).

## In the signal browser

The signal browser is the tree of scopes and signals on the left. :kbd[Cmd+B] shows or hides it.

| Mouse | Does |
| --- | --- |
| Double-click a signal | adds it to the waves |
| Click, :kbd[Shift]-click, :kbd[Cmd]-click | picks one signal, a run of them, or one more |
| Click a scope | opens or closes it |
| :kbd[Alt]-double-click a scope | adds its signals to the waves as a group, without opening it |
| Drag signals or a scope into the waves | adds them where you drop them. A scope comes in as a group |
| Right-click | adds the signals, a scope with or without its subscopes, or copies the path |
| Double-click or drag a decoder | adds it to the waves |

| Keys | Does |
| --- | --- |
| :kbd[Up], :kbd[Down] | moves through the tree |
| :kbd[Right], :kbd[Left] | opens or closes a scope |
| :kbd[Enter] | adds the picked signals, or a scope's own signals as a group |
| :kbd[Shift+Enter] | adds a scope with its subscopes, each as a group inside the last |
| :kbd[Escape] | goes back to the waves |

Adding more than 2,000 signals at once asks first, since each one has to be loaded.

## Everywhere

| Keys | Does |
| --- | --- |
| :kbd[Cmd+N] | opens a new window |
| :kbd[Cmd+O] | opens a file. Dropping a file on the window opens it too |
| :kbd[Cmd+R] | reloads the file |
| :kbd[Cmd+S], :kbd[Cmd+Shift+S] | saves the view as a `.weft` file, or saves it under a new name |
| :kbd[Cmd+W] | closes the window |
| :kbd[Cmd+Z], :kbd[Cmd+Shift+Z] | undoes or redoes a change to the view. :kbd[Ctrl+Y] redoes too on Windows and Linux |
| :kbd[Cmd+F] | jumps to the signal search |
| :kbd[Cmd+=], :kbd[Cmd+-], :kbd[Cmd+0] | zooms in, out, or to fit the whole file |
| :kbd[Cmd+B] | shows or hides the signal browser |
| :kbd[Cmd+,] | opens the settings |
| :kbd[Cmd+Q] | quits |
| :kbd[Cmd+H], :kbd[Cmd+Alt+H], :kbd[Cmd+M] | hides Weft, hides the other apps, or minimizes the window, on macOS |

## Cursor, baseline and markers

The cursor is the yellow line. The status bar shows its time, and the values column shows each row's
value there. The baseline is a second line to measure from: with both set, the status bar shows the
time between them. Markers are named times you can come back to, with :kbd[\[] and :kbd[\]] or from
the list :kbd[Shift+M] opens. Views remember all three.

Keys can't be changed yet.
