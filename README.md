# MOSS

MOSS is a security-oriented, tiling Wayland compositor workspace in Rust designed for Linux and BLFS (Beyond Linux From Scratch) environments. It pairs a Smithay-backed compositor core with a versioned Unix-socket IPC protocol, a sanitized status HUD, an offline build/vendor ledger, and OPSEC hardening scripts.

## Workspace Crates

| Crate | Purpose |
| --- | --- |
| `crates/moss` | Tiling Wayland compositor core (`bsp`, `master-stack`, `floating`, `monocle`), TOML config loader, interactive GUI/CLI startup mode picker, calloop Unix-socket IPC server, sanitized privacy-status reader, and Linux Smithay nested (Winit) + `drm-backend` (DRM/KMS/GBM/libinput/libseat) modules. |
| `crates/moss-ipc` | Versioned (`0.1.0`) JSON-lines IPC protocol (bounded 1 MiB frames), socket path resolution (`MOSS_SOCKET` -> `$XDG_RUNTIME_DIR/moss.sock` -> `/run/user/1000/moss.sock`), and validated privacy/telemetry status schemas. |
| `crates/mossctl` | Command-line controller for compositor commands, workspace/window queries, event subscriptions, and `mossctl [--json] privacy status`. |
| `crates/moss-hud` | Top-anchored `wlr-layer-shell` status bar and terminal probe (`--privacy-status`) displaying CPU/memory telemetry and coarse sanitized privacy states without leaking window titles or notification contents. |
| `crates/moss-ledger` | Local JSON build and supply-chain ledger (`init`, `record-build`, `vendor-check`, `show`) capturing compiler/Rust hardening flags, artifact SHA-256 digests, and vendored tree hashes. `vendor-check` says whether a tree changed since its last record. Parallel builds can share one ledger. |
| `crates/moss-launch` | Application launcher for the terminal: lists installed desktop entries, searches them, and starts one without a shell. Opens a terminal for itself when it has none (`Super+D`). |

## Architecture & Security Model

- **Strict privilege & secret boundary:** Network/Tor control and cryptographic keys stay outside the compositor and HUD. MOSS only reads allowlisted coarse status states (`network`, `proxy`, `tor`, `mesh`, `radio`, `kill_switch`) from regular, non-symlink, <= 512-byte files (on Linux: root-owned with no group/other write permissions). Missing, malformed, oversized, or untrusted files fail closed to `unknown`.
- **Interactive startup mode picker:** With `launch_mode = "choose"` in `config/moss.toml`, `moss` presents a terminal GUI/CLI selector (Up/Down or `k`/`j`, confirm with Enter, leave with `q` or Ctrl-C) before starting the compositor or dropping into `cli_shell`. Pass `--mode=gui` or `--mode=cli` to bypass the prompt.
- **BLFS hardening & verification:**
  - `blfs/OPSEC_HARDENING.md`: Least-privilege roles, `seatd`/`elogind` guidance, compiler/linker flags, Tor/nftables fail-closed patterns, and clipboard/swap hygiene.
  - `blfs/VERIFY.md`: End-to-end Linux/BLFS verification checklist for status-file policy, firewall rules, seat/Wayland/HUD runtime, and ELF binary audits.
  - `blfs/configure-seat-access.sh` & `blfs/hardening-env.sh`: Seat access setup and PIE/RELRO/BIND_NOW/NX/stack-protector build flags.

## Configuration

Settings are read from `/etc/moss/moss.toml` and then from `$XDG_CONFIG_HOME/moss/moss.toml` (`~/.config/moss/moss.toml` by default), which takes precedence. An unknown key or layout is an error that names the file. `mossctl reload-config` applies changed gaps, layout, terminal, and launcher to a running session; the other settings are used at the next start.

Copy `config/moss.toml` as your starting template:

```toml
[general]
terminal = "foot"
backend = "nested" # nested (Winit) or drm (Linux DRM/KMS)
launch_mode = "choose" # show GUI / CLI picker when `moss` starts
launcher = "moss-launch"
cli_shell = "" # empty uses $SHELL, then /bin/sh
layout = "bsp" # bsp, master-stack, floating, monocle
inner_gap = 5
outer_gap = 10
border_width = 2 # reserved: borders are not drawn yet
```

Default keybindings: `Super+Return` (terminal), `Super+D` (launcher), `Super+Q` (close active window), `Super+Arrow` (focus direction), `Super+Shift+Arrow` (move window), `Super+1` to `Super+9` (switch workspace), and `Super+Shift+1` to `Super+Shift+9` (move window to workspace). A key that runs a binding is not passed on to the focused window.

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

### Hardened release build & build ledger

```sh
. ./blfs/hardening-env.sh
cargo build --release --offline --workspace
moss-ledger --file ledger.json init
moss-ledger --file ledger.json record-build moss --version 0.1.0 --system cargo --artifact target/release/moss
```

## Status

- IPC, CLI, compositor state, layouts, keybindings, HUD, launcher, and ledger have automated tests. The nested backend has also been run on Linux (AArch64, in a virtual X11 display with software rendering) with several test windows and `moss-hud`.
- Not verified yet: the DRM/KMS backend on real hardware. It compiles.
- Not implemented yet: pointer and touch input, popups such as menus, window borders, and moving or resizing windows freely. Until then, the `floating` layout shows windows at full size on top of each other, like `monocle`.

## License

MIT. See [LICENSE](LICENSE).
