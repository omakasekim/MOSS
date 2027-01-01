# MOSS

MOSS is a security-oriented, tiling Wayland compositor workspace in Rust designed for Linux and BLFS (Beyond Linux From Scratch) environments. It pairs a Smithay-backed compositor core with a versioned Unix-socket IPC protocol, a sanitized status HUD, an offline build/vendor ledger, and OPSEC hardening scripts.

## Workspace Crates

| Crate | Purpose |
| --- | --- |
| `crates/moss` | Tiling Wayland compositor core (`bsp`, `master-stack`, `floating`, `monocle`), TOML config loader, interactive GUI/CLI startup mode picker, calloop Unix-socket IPC server, sanitized privacy-status reader, and Linux Smithay nested (Winit) + `drm-backend` (DRM/KMS/GBM/libinput/libseat) modules. Menus, mouse, touch, and touchpad gestures, several monitors, screen lock, and screenshots. |
| `crates/moss-ipc` | Versioned (`0.1.0`) JSON-lines IPC protocol (bounded 1 MiB frames), socket path resolution (`MOSS_SOCKET` -> `$XDG_RUNTIME_DIR/moss.sock` -> `/run/user/1000/moss.sock`), and validated privacy/telemetry status schemas. |
| `crates/mossctl` | Command-line controller for compositor commands, window, workspace, and output queries, screenshots, event subscriptions, and `mossctl [--json] privacy status`. |
| `crates/moss-hud` | Top-anchored `wlr-layer-shell` status bar on every screen, and terminal probe (`--privacy-status`). Displays the workspaces in use, CPU/memory telemetry, a clock, and coarse sanitized privacy states without leaking window titles or notification contents. |
| `crates/moss-ledger` | Local JSON build and supply-chain ledger (`init`, `record-build`, `vendor-check`, `show`) capturing compiler/Rust hardening flags, artifact SHA-256 digests, and vendored tree hashes. `vendor-check` says whether a tree changed since its last record. Parallel builds can share one ledger. |
| `crates/moss-launch` | Application launcher for the terminal: lists installed desktop entries, searches them, and starts one without a shell. Opens a terminal for itself when it has none (`Super+D`). |

## Architecture & Security Model

- **Strict privilege & secret boundary:** Network/Tor control and cryptographic keys stay outside the compositor and HUD. MOSS only reads allowlisted coarse status states (`network`, `proxy`, `tor`, `mesh`, `radio`, `kill_switch`) from regular, non-symlink, <= 512-byte files (on Linux: root-owned with no group/other write permissions). Missing, malformed, oversized, or untrusted files fail closed to `unknown`.
- **Nothing watches the screen or the clipboard:** There is no protocol for recording the screen, listing windows, or reading the clipboard in the background. Screenshots are taken only by the key or through the owner-only socket, never while the screen is locked, and windows with a `private` rule are left blank in them.
- **Input goes where you look:** Only the focused window gets the keys and the clipboard. A program cannot take the focus by itself: its window gets an orange border until you go there. Menus can hold the input only for the program in use. Input methods and virtual keyboards are off unless `allow_input_methods` is set.
- **Locking fails closed:** An external locker (`swaylock` by default) draws the lock screen and checks the password, so MOSS never sees it. If the locker crashes, the screen stays locked and black until another one starts with `Super+L`.
- **Sandboxes stay boxed:** Programs that Flatpak and others connect through `wp_security_context_v1` cannot place bars, lock the screen, or act as input methods.
- **Hostile clients:** Broken messages, absurd sizes, and programs that vanish in the middle of a drag or menu end the connection of that program only. The test suite runs real Wayland clients that do all of this.
- **Interactive startup mode picker:** With `launch_mode = "choose"` in `config/moss.toml`, `moss` presents a terminal GUI/CLI selector (Up/Down or `k`/`j`, confirm with Enter, leave with `q` or Ctrl-C) before starting the compositor or dropping into `cli_shell`. Pass `--mode=gui` or `--mode=cli` to bypass the prompt.
- **BLFS hardening & verification:**
  - `blfs/OPSEC_HARDENING.md`: Least-privilege roles, `seatd`/`elogind` guidance, compiler/linker flags, Tor/nftables fail-closed patterns, and clipboard/swap hygiene.
  - `blfs/VERIFY.md`: End-to-end Linux/BLFS verification checklist for status-file policy, firewall rules, seat/Wayland/HUD runtime, and ELF binary audits.
  - `blfs/configure-seat-access.sh` & `blfs/hardening-env.sh`: Seat access setup and PIE/RELRO/BIND_NOW/NX/stack-protector build flags.

## Configuration

Settings are read from `/etc/moss/moss.toml` and then from `$XDG_CONFIG_HOME/moss/moss.toml` (`~/.config/moss/moss.toml` by default), which takes precedence. An unknown key or value is an error that names the file. `Super+Shift+R` or `mossctl reload-config` applies them to a running session, apart from `backend`, `launch_mode`, and `[startup]`.

[`config/moss.toml`](config/moss.toml) lists every setting with its default. Copy it as your starting template:

```toml
[general]
terminal = "foot"
launcher = "moss-launch"
lock_command = "swaylock -f"
backend = "auto" # nested within another desktop, drm on a console
launch_mode = "choose" # show GUI / CLI picker when `moss` starts
layout = "bsp" # bsp, master-stack, floating, monocle
inner_gap = 5
outer_gap = 10
border_width = 2

[startup]
commands = ["moss-hud"]

[input]
xkb_layout = "us,kr"
xkb_options = "grp:alt_shift_toggle"
natural_scroll = true

[idle]
lock_after = 300 # seconds
screens_off_after = 600

[keybindings]
"Super+B" = "spawn firefox"

[[outputs]]
name = "DP-1"
mode = "2560x1440@144"
scale = 1.25
position = [0, 0]

[[rules]]
app_id = "org.keepassxc.*"
private = true # left blank in screenshots
```

### Keys

| Keys | Action |
| --- | --- |
| `Super+Return` / `Super+D` | Open a terminal / the launcher |
| `Super+Q` | Ask the focused window to close |
| `Super+Arrow` / `Super+Shift+Arrow` | Move the focus / the window, also to the next screen |
| `Super+Ctrl+Arrow` | Resize the window |
| `Super+1` to `Super+9` / with `Shift` | Switch workspace / move the window there |
| `Super+Space` | Let the window float, or put it back into the tiles |
| `Super+F` / `Super+M` | Fullscreen / maximize a floating window |
| `Super+Tab` | Next layout |
| `Super+L` | Lock the screen |
| `Print` or `Super+Shift+S` | Save a screenshot of the focused screen in `~/Pictures`, or in the home folder if there is none |
| `Super+Shift+R` / `Super+Shift+E` | Reload the configuration / end the session |
| `Ctrl+Alt+F1` to `F12` | Switch to another console |

`[keybindings]` adds to these, replaces them, or removes them with `"none"`. Each can run any command of `mossctl`. A key that runs a binding is not passed on to the focused window.

### Mouse and touch

A click or tap focuses a window. `Super` and the left button move it: a floating window goes anywhere, a tiled one changes places with the tile it is dropped on. `Super` and the right button resize it from the nearest corner, and the tiles around it follow. Programs can also start both themselves, for example from their title bar.

### Suspending and idling

`[idle]` covers locking and switching the screens off. To lock before the computer sleeps, let [`swayidle`](https://github.com/swaywm/swayidle) do it, which needs logind: `commands = ["swayidle -w before-sleep 'swaylock -f'"]`.

## Building & Testing

### Host build & tests (macOS or Linux)

```sh
cargo fmt --all -- --check
cargo check --workspace --locked
cargo test --workspace --locked
```

### Linux with DRM/KMS backend

Requires Linux development headers/libraries for Wayland, `xkbcommon`, `libudev`, `libinput`, `libseat`, `egl`, `gbm`, `libdrm`, and `libdisplay-info`:

```sh
cargo check --workspace --features moss/drm-backend --locked
cargo test --workspace --features moss/drm-backend --locked
cargo build --workspace --bins --features moss/drm-backend --locked
```

Install the programs, and for a login manager the session entry, which then starts MOSS with the configured backend:

```sh
install -m 0755 target/release/{moss,mossctl,moss-hud,moss-launch,moss-ledger} /usr/local/bin/
install -m 0644 config/moss.desktop /usr/share/wayland-sessions/
```

On a console, log in and run `moss`. It needs `seatd` or logind for the devices, and never root. Two variables help with difficult graphics cards: `MOSS_DRM_DEVICE=/dev/dri/card1` picks the card, and `MOSS_NO_SCANOUT=1` draws the cursor and fullscreen windows without the hardware planes. `MOSS_ALLOW_SOFTWARE_RENDERING=1` accepts a card that cannot draw by itself, as in many virtual machines.

### Hardened release build & build ledger

```sh
. ./blfs/hardening-env.sh
cargo build --release --offline --workspace --features moss/drm-backend
moss-ledger --file ledger.json init
moss-ledger --file ledger.json record-build moss --version 0.3.0 --system cargo --artifact target/release/moss
```

## Status

- All crates have automated tests. Those of the compositor include real Wayland clients that talk to it: windows, menus, mouse, touch, clipboard, bars, locking, several screens, and programs that mean harm.
- The nested backend runs on Linux with software rendering, tried with terminals, GTK 3 and 4, and a video player.
- The DRM/KMS backend has been run on a virtual computer (QEMU, `virtio-gpu`, `seatd`, as an ordinary user): keyboard, mouse, touch, two monitors that come and go, modes, scaling, rotation, switching consoles, switching the screens off, and locking.
- Not verified yet: the DRM/KMS backend on real hardware. Graphics cards differ, so expect surprises there, and please report them.
- Not supported: programs for X11, drawing tablets, and sharing the screen in calls. The last one would need a way for programs to watch the screen. With several graphics cards, only the monitors of one of them are used.

## License

MIT. See [LICENSE](LICENSE).
