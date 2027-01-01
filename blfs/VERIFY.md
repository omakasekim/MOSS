# MOSS Linux and BLFS Verification

Run these checks on the Linux/BLFS target after installing MOSS. Commands that change permissions, install a status fixture, or alter firewall policy are marked as such. Use a disposable test host or a recovery console before testing firewall rules. The network services below are optional; skip a service-specific command only when that service is not installed, and record that fact in the package ledger.

## Workspace and status-file policy

From the MOSS source root, with the target Linux Rust toolchain and development libraries installed:

```sh
cargo fmt --all -- --check
cargo check --workspace --features moss/drm-backend --offline
cargo test --workspace --features moss/drm-backend --offline
cargo test -p moss-ipc --test status_feeds --offline
```

Create a root-owned aggregate status feed for a live compositor test. This replaces `/run/moss/privacy-status`; save and restore the service's real file if it is already in use.

```sh
sudo install -d -o root -g root -m 0755 /run/moss
printf '%s\n' '{"schema_version":1,"status":{"network":"online","proxy":"up","tor":"unknown","mesh":"unknown","radio":"unknown","kill_switch":"on"}}' | sudo tee /run/moss/privacy-status >/dev/null
sudo chown root:root /run/moss/privacy-status
sudo chmod 0644 /run/moss/privacy-status
stat -c '%U:%G %a %F %n' /run/moss/privacy-status
```

Expected: `root:root 644 regular file`. Group/world write must be rejected. These commands temporarily change the live feed's mode, so restore `0644` immediately after checking:

```sh
sudo chmod 0664 /run/moss/privacy-status
mossctl --json privacy status
sudo chmod 0644 /run/moss/privacy-status
```

Expected while mode is `0664`: every state from the aggregate feed is `unknown`. Confirm the Linux-only file policy test actually runs (it is target-gated in source, not replaced with a host fake):

```sh
cargo test -p moss --bin moss linux_trust_policy_uses_actual_file_owner --offline
cargo test -p moss --bin moss privacy_status_file_reader_rejects_group_or_other_writable_files --offline
```

To exercise the real root-owner acceptance path, use a running unprivileged compositor reading the root-owned feed above. The Linux owner test also records whether the test file's actual owner is root. Do not run Cargo as root on a normal workstation. Verify symlink and special-file rejection with the workspace file-reader tests and confirm malformed JSON, duplicate fields, wrong provider identity, unsupported schema versions, and files over 512 bytes all return `unknown`.

Per-provider feeds use the same ownership/mode policy and this schema, with the `provider` matching the configured provider path:

```sh
printf '%s\n' '{"schema_version":1,"provider":"tor","status":"up"}' | sudo tee /run/moss/tor-status >/dev/null
sudo chown root:root /run/moss/tor-status
sudo chmod 0644 /run/moss/tor-status
stat -c '%U:%G %a %F %n' /run/moss/tor-status
```

Set `MOSS_TOR_STATUS_FILE=/run/moss/tor-status` in the compositor's launch environment to enable that provider file. Other provider environment names and supported schemas are listed in `OPSEC_HARDENING.md`.

## Firewall and network isolation

Validate the installed configuration and inspect the active rules:

```sh
sudo nft -c -f /etc/nftables.conf
sudo nft list ruleset
```

Review the output chain for a default-drop policy, explicit loopback allowance, and only the intended tunnel/proxy egress. Confirm no broad accept rule permits direct clearnet traffic when a tunnel or proxy is down. In a disposable network namespace with the intended killswitch loaded, stop the tunnel/proxy and verify a direct request fails; restart it and verify only the configured tunnel/proxy route succeeds. Check IPv4, IPv6, and DNS separately. Do not apply an unreviewed ruleset to a remote host.

## Proxy, Tor, mesh, and radio services

Run the checks for services configured on the target:

```sh
torsocks curl -fsS https://check.torproject.org/api/ip
curl -fsS -o /dev/null -w '4get HTTP %{http_code}\n' http://127.0.0.1:8080/
curl --proxy socks5h://127.0.0.1:9050 -fsS https://check.torproject.org/api/ip
yggdrasilctl getPeers
birdc show protocols
wg show
rnstatus
test -c /dev/ttyUSB0 && test -r /dev/ttyUSB0 && stty -F /dev/ttyUSB0 -a
```

The Tor API should report a Tor exit address; the SOCKS command uses remote hostname resolution (`socks5h`). The local search frontend should answer only on loopback port 8080. Inspect the service bind address with `ss -lntup` and confirm it is not exposed on a LAN interface. `yggdrasilctl` should report configured peers, `birdc` should show the expected BGP protocols, `wg show` should list only intended interfaces/peers, and the RNode checks should succeed only when the device is connected and accessible. These service reports do not replace DNS/IP leak checks or packet-level killswitch testing.

## Seat, Wayland, compositor, and HUD

From an ordinary, non-root graphical session:

```sh
id
printf 'WAYLAND_DISPLAY=%s\nXDG_RUNTIME_DIR=%s\nXDG_SESSION_ID=%s\n' "$WAYLAND_DISPLAY" "$XDG_RUNTIME_DIR" "$XDG_SESSION_ID"
pgrep -a seatd || true
test -n "${XDG_SESSION_ID:-}" && loginctl session-status "$XDG_SESSION_ID"
loginctl seat-status seat0
moss --mode=gui
```

Confirm MOSS starts without setuid or file capabilities and retains the active seat session. In a second terminal connected to the same MOSS session, run:

```sh
mossctl --json privacy status
mossctl --json workspaces
timeout 5s moss-hud
```

`mossctl` should return valid JSON and only allowlisted coarse privacy states. `moss-hud` should map a top-anchored `wlr-layer-shell` surface and show CPU/memory plus the sanitized states without titles or notification contents; `timeout` normally exits with status 124 after stopping the running HUD. The compositor used for this check must advertise `zwlr_layer_shell_v1`. `moss-hud --privacy-status` remains available for terminal-only diagnostics.

On a console (`backend = "drm"` or `"auto"`), also check what depends on the hardware:

- Plug a monitor out and in again. `mossctl outputs` should follow, and the windows should return to it.
- Switch to another console with `Ctrl+Alt+F3` and back. Nothing typed there may arrive in a MOSS window.
- `mossctl outputs-power off`, then move the mouse: the screens go dark and come back.
- `mossctl quit` and `kill -TERM $(pgrep -x moss)` both give the console back and leave no socket in `$XDG_RUNTIME_DIR`.

Check the lock with a second console at hand, in case the locker cannot check your password:

```sh
mossctl lock
pkill -KILL -x swaylock # from the other console
```

The screen must stay black and locked after the locker is killed, `mossctl screenshot` must fail, and no keybinding but `Super+L` may work. `Super+L` starts a new locker, which unlocks with the password. `swaylock` needs its PAM service file (`/etc/pam.d/swaylock`) for that.

Check that private windows stay out of pictures. Add a rule with `private = true` for a window to the configuration, reload it, and take a screenshot:

```sh
mossctl reload-config
mossctl --json screenshot /tmp/check.png
stat -c '%a' /tmp/check.png
```

The window should be blank in the picture, and the mode `600`.

## ELF hardening and native dependency audit

Build the release artifacts with the hardening environment, then inspect each ELF file:

```sh
. ./blfs/hardening-env.sh
cargo build --release --offline --workspace --features moss/drm-backend
for binary in target/release/moss target/release/mossctl target/release/moss-hud target/release/moss-launch target/release/moss-ledger; do
  test -x "$binary" || continue
  printf '\n== %s ==\n' "$binary"
  readelf -h "$binary" | grep 'Type:'
  readelf -lW "$binary" | grep -E 'GNU_RELRO|GNU_STACK'
  readelf -dW "$binary" | grep -E 'BIND_NOW|FLAGS.*NOW' || true
  ldd "$binary"
done
```

Expect PIE (`DYN`), a `GNU_RELRO` segment, eager binding (`BIND_NOW`/`NOW`), and a non-executable `GNU_STACK` (`RW`, never `RWE`). Review `ldd` output against the target's normal C runtime and MOSS allowlist: Wayland client/server, xkbcommon, udev, input, seat, EGL/GLESv2, GBM, DRM, pixman, and display-info. Investigate any additional desktop toolkit, scripting runtime, or unexpected system library before packaging. If installed, run `checksec --file=target/release/moss` and repeat for each binary.

Confirm no privileged executable metadata:

```sh
find /usr/local/bin/moss /usr/local/bin/mossctl /usr/local/bin/moss-hud /usr/local/bin/moss-launch /usr/local/bin/moss-ledger -type f -perm /6000 -ls
getcap /usr/local/bin/moss /usr/local/bin/mossctl /usr/local/bin/moss-hud /usr/local/bin/moss-launch /usr/local/bin/moss-ledger 2>/dev/null || true
```

Both commands should produce no MOSS executable entries. Record the effective flags, compiler/toolchain, dependency audit, and artifact checksums with `moss-ledger`.
