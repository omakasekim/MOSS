# Changelog

## [0.3.0] - 2027-01-02

The compositor now has everything that the README of 0.2.0 listed as missing, and what a desktop
for every day needs beyond that. Configuration files of 0.2.0 still work.

### Added

Windows

- Mouse and touch. A click or tap focuses, and reaches the program.
- Menus, tooltips, and other popups. They stay on the screen, can be nested, and close with a
  click elsewhere.
- Borders, in a colour that says which window has the focus or asks for attention.
- Floating windows that can be moved and resized freely, with `Super` and the mouse or by the
  program. Dialogs float over their window in the size they like. Tiles are resized and swapped
  the same way.
- Fullscreen and maximized windows, by key or when a program asks.
- Rules that send windows to a workspace, let them float, or keep them out of screenshots.

Session

- Screen locking with any locker that speaks `ext-session-lock-v1`. If it crashes, the screen
  stays locked.
- Locking and switching the screens off after a while without input.
- Screenshots, as a file that only the user can read.
- Your own keybindings, keyboard layout, colours, cursor, and touchpad and mouse settings.
  Everything but the backend and the startup commands changes with `reload-config`.
- `backend = "auto"`, the new default: a window within another desktop, the screens themselves
  on a console.
- `config/moss.desktop` for login managers.

Screens (DRM backend)

- Several monitors, each with its own workspace, mode, scale, place, and rotation. Windows go to
  another screen and come back when a monitor is unplugged and plugged in again.
- Frames follow the monitor's refresh rate, the cursor and fullscreen windows use the hardware
  planes, and programs can draw with the graphics card.
- A graphics card that cannot draw by itself is accepted with `MOSS_ALLOW_SOFTWARE_RENDERING=1`.

Protocols for programs: fractional scaling, viewports, presentation times, cursor shapes, pointer
locking and relative motion for games, touchpad gestures, selection with the middle button, idle
inhibition and notification, activation, window handles for portals, security contexts for
sandboxes, and, if allowed, input methods.

`mossctl`: `focus-window`, `resize`, `next-layout`, `toggle-fullscreen`, `toggle-maximized`,
`focus-output`, `move-to-output`, `outputs`, `outputs-power`, `screenshot`, `lock`, and
`clear-clipboard`, and events for outputs, urgent windows, and the lock.

`moss-hud`: a bar on every screen, with the workspaces in use and a clock. What is down stands
out. It is sharp on scaled screens and shortens itself on narrow ones.

`moss-launch`: opens in a small floating window, and leaves out entries meant for other desktops.

### Fixed

- Copy and paste did not work between programs.
- On the DRM backend, the session ended when a monitor was plugged in or out.
- On the DRM backend, switching to another console could end the session.
- Held keys repeated 200 times per second after a fifth of a second.
- The nested backend drew without pause, even if nothing had changed.
- Ending MOSS with a signal left its sockets behind.
- Red and blue were swapped in the colours of `moss-hud`.
- Gaps of an odd width were a pixel short, and a gap of 1 was none.
- `reload-config` reset layouts that had been chosen by hand.
- A list of very many windows was too large for the socket, and `mossctl windows` failed.
- The hardened release build with `blfs/hardening-env.sh` failed to link.
- `moss-ledger` made a ledger that had been opened to others private again with every record.

### Changed

- Smithay 0.7.1, which fixes a crash with the cursor on some graphics cards.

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
