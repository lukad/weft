---
title: Folder trust
description: Why Weft asks before it runs the filters and decoder programs that views and project files name.
---

Views and project files can name [filters](/docs/value-filters/) and
[decoder programs](/docs/decoder-programs/), and those programs can do anything you can. So Weft only
runs them once you trust the folder they came from: the [project file's](/docs/project-file/) folder,
or the view's. For a GTKWave save file, that's the save file's folder.

Until then the window is in restricted mode. When the file opens, the :ui[Restricted Mode] dialog lists
what Weft didn't run and lets you choose between :ui[Trust and Run] and :ui[Stay Restricted]. The rows
those programs would fill stay empty, and the :ui[Restricted] button in the status bar asks again.

- Trusting a folder also trusts the folders inside it, and Weft remembers your choice.
  :ui[Trust all folders in] trusts a parent folder instead, like the one you keep your checkouts in, so
  nothing inside it asks again.
- :menu[File > Folder Trust...] shows whether the folder is trusted and lets you take the trust back.
  Programs from that folder stop right away.
- Filters and decoder programs you add yourself, from a dialog or the command line, follow the same rule.
  In a folder you don't trust, Weft asks right away, and the command line warns that the program is
  waiting.
- [Maps](/docs/value-maps/) and the built-in [decoders](/docs/decoders/) don't run any programs, so they
  always work.
