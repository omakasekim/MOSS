# Changelog

## [0.2.0] - 2026-12-24

### Added
- `moss-launch` was a placeholder that did nothing. It now lists the installed desktop
  entries, searches them, and starts one.
- `moss-ledger vendor-check` says whether the tree changed since the last record of the
  same folder.
- Settings are also found through `XDG_CONFIG_HOME`.

### Fixed

Compositor

- Keys went to a window that was not the focused one: the keyboard did not follow the focus
  when it moved, when the workspace changed, or when a window closed. In the nested backend,
  moving the pointer gave the keys to the first window.
- `mossctl kill-active` took the window off the screen but left its program running unseen.
  The program is now asked to close, as with `Super+Q`.
- Keybindings on the DRM backend compared XKB keycodes with input-event codes, which are 8
  lower, so none of them worked.
- Keys that run a binding were also typed into the focused window.
- Windows were told their size only once, when they opened, and kept it after the layout
  changed.
- In the monocle and floating layouts, windows lie on top of each other. The oldest was always
  in front, and the focus could not be moved. The focused window is now in front, and the
  arrows step through all of them.
- A bar such as `moss-hud` was given the whole output. Its size, anchors, margins, and
  reserved strip are now used, and windows keep clear of the strip.
- `mossctl reload-config` answered "ok" and did nothing.
- When a window in the background closed, the focus jumped to the last window.
- Very large gaps overflowed. Gaps are limited to 1000 pixels.
- The stack of the master-stack layout was out of line with the master window.
- Programs that had ended stayed as zombies until the end of the session.
- Window titles were always "Wayland window".
- The nested backend ignored `[startup] commands`.

Socket and tools

- Answers larger than the socket buffer were cut off, and a malformed request got no answer.
- The startup menu was printed as a staircase, could not be left with Ctrl-C, and lost keys
  after Escape.
- `moss` and `mossctl` ignored arguments they did not know, so `mossctl quit --help` ended
  the session. `mossctl help` was reported as an error.
- `moss-ledger` lost records when several processes added one at the same time, replaced a
  linked ledger with a file, and printed an empty ledger when the file did not exist.
- File names with a backslash or invalid UTF-8 could give two different vendored trees the
  same digest. Digests of all other trees are unchanged.
- Mistakes in the configuration were ignored or reported without the name of the file.
