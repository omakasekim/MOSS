# MOSS OPSEC and Hardening

This is an OpenBSD-inspired Linux plan: keep the compositor small, separate privileged services, expose narrow interfaces, and use kernel-enforced process boundaries where they work on the target BLFS host. Linux does not provide `pledge(2)`/`unveil(2)` compatibility; use service-manager sandboxing, `no_new_privs`, seccomp, namespaces, and Landlock as separate controls after feature testing. Do not describe these controls as a complete sandbox.

## 1. Privileges and device access

### Process roles

- Run `moss`, `mossctl`, `moss-hud`, and `moss-launch` as the logged-in, non-root desktop user. Ship no setuid bits and no file capabilities on these binaries.
- Prefer `seatd` or an active `elogind`/logind session to mediate DRM and input access. MOSS should receive the device descriptors for its active session through libseat; it should not elevate itself to open devices directly.
- Keep network/Tor control in the network service, and key/secret operations in terminal tools such as GnuPG. The compositor and HUD must not store network credentials or private keys.
- Keep `moss-hud` read-only for `/proc`, `/sys`, and the sanitized privacy status interface. Do not grant it seat, DRM, input, or network-administration privileges. `moss-launch` inherits the user's normal authority and must never run elevated.

### seatd profile

1. Build/install seatd using the target BLFS package instructions. Run its system service with only the privileges seatd requires to mediate device access; do not make the MOSS binary setuid or give it `CAP_SYS_ADMIN`/`CAP_SYS_TTY_CONFIG`.
2. Configure the seatd socket with a dedicated `seat` group and mode `0660`; keep the parent runtime directory non-world-writable. Use the package's supported service options for socket path and group.
3. Add the ordinary desktop account to `seat` with `sudo ./blfs/configure-seat-access.sh seatd USER`, then log out and back in. The helper does not add `video` or `input` membership.
4. Start MOSS from the active local seat session. If using direct device access without seatd/elogind, document the exact udev rules and group grants required for that machine; do not silently widen permissions globally.

### elogind profile

1. Install/configure elogind according to the BLFS host's init and session setup. Log in through an active local session so libseat can obtain the session's DRM/input descriptors.
2. Run `./blfs/configure-seat-access.sh elogind USER` for the no-group-change checklist. It makes no privileged changes. Do not add the user to `video`/`input` by default for this profile.
3. Verify the session manager backend is selected and that an ordinary-user MOSS session can open and release devices cleanly. If not, inspect the session-manager and udev configuration before considering narrower per-device ACL/group changes.

The helper's group changes are persistent and require a new login session. Review the script before running it on a target host.

## 2. Build hardening

Source the environment before building applicable BLFS C/C++ packages or Rust binaries:

```sh
. ./blfs/hardening-env.sh
./configure --prefix=/usr
make
```

For MOSS:

```sh
. ./blfs/hardening-env.sh
cargo build --release --offline --workspace --features moss/drm-backend
```

The C/C++ flags enable PIE, stack protector, stack-clash protection, FORTIFY, format checking, RELRO, eager binding, and a non-executable stack on supported GCC/GNU ld targets. Set `FORTIFY_LEVEL=2` on older glibc/toolchains that do not support level 3. Package build systems can override flags; record the effective flags for each package in `moss-ledger` rather than assuming every upstream build honored them.

Initialize the local JSON ledger, then record package flags and installed artifacts after each successful build:

```sh
moss-ledger init
moss-ledger record-build zlib --version 1.3.1 --system autotools \
  --configure-flags './configure --prefix=/usr' \
  --artifact /usr/lib/libz.so
moss-ledger vendor-check .cargo/vendor --lockfile Cargo.lock
```

Build records capture the current C/C++/linker/Rust flag environment, rustc version, target, and SHA-256/size for each supplied artifact. `vendor-check` computes a deterministic SHA-256 over sorted vendor paths, lengths, and contents, records the Cargo.lock checksum, and says whether the tree changed since its last record. Run `moss-ledger show` to inspect the ledger. The ledger does not infer whether the flags were honored; pair it with the binary checks below.

Rust uses LLVM and the platform linker. The script applies PIC/PIE and linker RELRO/NX flags through `RUSTFLAGS`; it does not claim that C compiler-only FORTIFY or stack-clash flags instrument Rust code. Record rustc version, target triple, linker, effective `RUSTFLAGS`, and any unsupported flags in the ledger. Do not enable a nightly-only Rust hardening switch in a stable build without an explicit toolchain decision.

### Binary checks

Run these checks on each release artifact and archive the output with the ledger entry:

```sh
readelf -h target/release/moss | grep 'Type:'       # expect DYN for PIE
readelf -lW target/release/moss | grep GNU_RELRO    # expect a GNU_RELRO segment
readelf -dW target/release/moss | grep -E 'BIND_NOW|FLAGS.*NOW'
readelf -lW target/release/moss | grep GNU_STACK    # expect RW, never RWE
find /usr/local/bin/moss* -type f -perm -4000 -print
getcap /usr/local/bin/moss /usr/local/bin/mossctl /usr/local/bin/moss-hud /usr/local/bin/moss-launch 2>/dev/null || true
```

The last two commands should report no privileged MOSS executable. Inspect dynamic dependencies against the MOSS allowlist before packaging. Avoid network daemons, telemetry, and self-updaters in the base MOSS session.

## 3. Tor and network compartmentalization

MOSS does not configure Tor or the host firewall. Keep that policy in a separate network namespace or a reviewed system firewall configuration. Do not use MOSS IPC to send destinations, DNS names, Tor circuits, credentials, or traffic history.

For BLFS, build Tor as an optional system package after its required `libevent`, OpenSSL, and zlib development files are installed. Use the Tor source release's supported `./configure` options and system libraries, record the effective CFLAGS/LDFLAGS and `config.log`, and run it as a dedicated unprivileged service account with a private data directory. Keep Tor's control socket unavailable to the MOSS UI/HUD. The Tor Project's [source-build notes](https://community.torproject.org/tr/onion-services/setup/install/) list these core prerequisites.

For a local SOCKS profile, bind Tor only to loopback, for example:

```text
SocksPort 127.0.0.1:9050 IsolateSOCKSAuth
```

Use an application SOCKS5 implementation that sends the destination hostname to Tor (`socks5h`/SOCKS5 domain-name request) so the application does not resolve it locally. Applications that cannot use remote-DNS SOCKS correctly need a separately reviewed wrapper or network namespace; do not assume that setting a proxy variable routes DNS through Tor. Use distinct SOCKS authentication/isolation tokens for distinct application or identity contexts where the client supports them. Tor's specification explains stream isolation and why logically separate streams should not share circuits: <https://spec.torproject.org/path-spec/stream-isolation.html>.

SOCKS is the preferred desktop profile because each application can select a proxy and use SOCKS5 hostname requests for remote DNS. For an isolated transparent-proxy namespace, Tor can additionally listen on local-only `TransPort 127.0.0.1:9040` and `DNSPort 127.0.0.1:9053`. Firewall rules must redirect only the selected namespace/user's TCP and DNS traffic to those ports, exempt the Tor service itself, and drop anything that misses the redirect. Tor handles TCP through `TransPort`; block unsupported UDP/QUIC or route it through a separately reviewed mechanism. Use `AutomapHostsOnResolve 1` only when applications need Tor's virtual-address mapping (for example, for onion names resolved before connecting). Do not mix DNSPort use with ordinary resolver fallback; verify DNS queries stay inside the chosen Tor namespace. Tor's port and isolation behavior is described in [`torrc(5)`](https://manpages.debian.org/bookworm/tor/torrc.5.en.html) and its [stream isolation specification](https://spec.torproject.org/proposals/171-separate-streams.html).

A host-level nftables output chain can implement a fail-closed profile by allowing loopback for local SOCKS connections and non-loopback egress only from the dedicated Tor account. Treat this as a design sketch, adapt it to the host's network manager and IPv4/IPv6 setup, then validate it in a separate namespace before installation:

```nft
 table inet moss_proxy_only {
   chain output {
     type filter hook output priority filter; policy drop;
     oifname "lo" accept
     meta skuid "tor" accept
   }
 }
```

This deliberately blocks ordinary-user direct egress, including DHCP and other services not explicitly handled. Add only reviewed exceptions; do not add a broad established-flow accept that can keep pre-existing direct connections alive. Validate syntax with `nft -c -f /etc/nftables.conf`, inspect the active ruleset with `nft list ruleset`, and test that ordinary-user direct IPv4/IPv6 and DNS egress fail while Tor's SOCKS path works. Keep a recovery console available while testing firewall changes.

### Sanitized status hook

`mossctl privacy status` and the default `moss-hud` layer-shell bar use the MOSS Unix socket (`MOSS_SOCKET`) to retrieve only coarse states: `network=online|offline|unknown`, `proxy=up|down|unknown`, `tor=up|down|unknown`, `mesh=up|down|unknown`, `radio=up|down|unknown`, and `kill_switch=on|off|unknown`. The bar also reads CPU counters from `/proc/stat` and memory totals from `/proc/meminfo`; it does not display titles, notifications, addresses, interface names, or peer metadata. `moss-hud --privacy-status` is a text diagnostic for the same sanitized IPC response.

The canonical aggregate file at `/run/moss/privacy-status` (overridden by `MOSS_PRIVACY_STATUS_FILE`) is one JSON object plus an optional newline, with schema version 1:

```json
{"schema_version":1,"status":{"network":"online","proxy":"up","tor":"unknown","mesh":"unknown","radio":"unknown","kill_switch":"on"}}
```

The reader validates the version, exact field set, JSON types, and allowlisted states; duplicate and unknown JSON fields are rejected. `moss-ipc` exposes validated parser/writer functions so service adapters can use the same schema. The legacy `key=value` aggregate remains accepted for compatibility, but new providers should write canonical JSON. Network and kill-switch overrides use `MOSS_NETWORK_STATUS_FILE` and `MOSS_KILL_SWITCH_STATUS_FILE` and contain the same aggregate schema (or legacy key/value form).

Service-specific provider files use `{"schema_version":1,"provider":"yggdrasil","status":"up"}`. The `provider` must match the environment variable selecting that path. Supported names and variables are: `proxy` / `MOSS_PROXY_STATUS_FILE`, `tor` / `MOSS_TOR_STATUS_FILE`, `mesh` / `MOSS_MESH_STATUS_FILE`, `radio` / `MOSS_RADIO_STATUS_FILE`, `yggdrasil` / `MOSS_YGGDRASIL_STATUS_FILE`, `cjdns` / `MOSS_CJDNS_STATUS_FILE`, `bird2` / `MOSS_BIRD2_STATUS_FILE`, `wireguard` / `MOSS_WIREGUARD_STATUS_FILE`, `netsukuku` / `MOSS_NETSUKUKU_STATUS_FILE`, `rnsd` / `MOSS_RNSD_STATUS_FILE`, and `rnode` / `MOSS_RNODE_STATUS_FILE`. Mesh and radio subproviders reduce to one coarse state: `up` if any configured provider is up, otherwise `down` if any is down, otherwise `unknown`. This interface standardizes status records; a separately reviewed adapter must obtain each underlying daemon state. These are provider-reported states, not proof that traffic is routed safely; verify firewall behavior independently.

On Linux, MOSS opens only regular, root-owned files that are not writable by group or other; symlinks and special files are rejected, and reads are capped at 512 bytes. Keep status files root-owned and read-only for the desktop user. The status reader never logs their contents. No address, interface, peer key, DNS name, destination, circuit, stream, or authentication metadata is accepted for display.

## 4. PGP, keys, clipboard, and memory

- Generate a primary OpenPGP key on an offline/air-gapped machine when the threat model requires it. Keep the primary key and revocation certificate offline; export only the needed signing/encryption subkeys to the online workstation. Verify fingerprints through an independent channel and keep encrypted offline backups.
- GnuPG with terminal `pinentry-curses` (or another terminal pinentry) is the default signing/encryption flow. Avoid putting passphrases in command arguments, shell history, environment variables, or MOSS config. Do not enable GnuPG loopback pinentry globally; loopback sends the passphrase to the caller and should be reserved for specifically reviewed automation. GnuPG documents the loopback mode and agent policy: <https://gnupg.org/documentation/manuals/gnupg26/gpg-agent.1.html>.
- Sequoia OpenPGP is a Rust option for future MOSS tooling. Keep key material in a separate command-line process and avoid linking crypto/key state into the compositor or HUD.
- Clipboard-history daemons do not work in a MOSS session: only the focused window can read the clipboard. `mossctl clear-clipboard` forgets what was copied or selected, and can be bound to a key. Clear the current selection after use, and avoid copying secrets into ordinary GUI applications.
- Encrypt swap or disable it according to the machine's operational requirements. Avoid crash dumps and verbose logs for secret-handling tools; minimize key/passphrase lifetime in memory. These steps reduce exposure but do not erase all memory remnants.

## 5. Messaging and endpoint separation

Use separate OS users/profiles or a dedicated VM for Signal identities that should not mix with general browsing. Keep browser sessions, downloads, contact databases, and notification histories separated. Treat a linked Signal Desktop as another copy of account data: review the linked-device list and choose whether to transfer history during pairing. Signal documents that linking can synchronize recent chat/media history: https://support.signal.org/hc/en-us/articles/360007320551-Linked-Devices. Disable or minimize notification previews in the application and OS. Before screen sharing or recording, hide or stop HUD/notifications and verify that window titles are redacted; never assume screen sharing excludes the status bar. `moss-hud` shows no titles at all. MOSS offers programs no way to record the screen, and windows with a `private` rule are left blank in its own screenshots. `mossctl windows` does list titles, to the owner of the session only. Do not place message contents, contact names, or notification previews in MOSS IPC events or logs.

## 6. HUD privacy defaults and service isolation

- `moss-hud` shows no window titles or notification bodies, and has no option to. It must not show IP addresses, DNS names, Wi-Fi SSIDs, Tor circuits, or per-process network destinations.
- When using systemd on a target BLFS host, evaluate `NoNewPrivileges=yes`, `ProtectSystem=strict`, `ProtectHome=read-only`, `PrivateTmp=yes`, `RestrictSUIDSGID=yes`, `LockPersonality=yes`, and a narrow `RestrictAddressFamilies=` for the HUD. These options are not universal: test each one against the actual `/proc`, `/sys`, Wayland, and IPC paths. Do not copy `PrivateDevices=yes` onto a DRM compositor without verifying device-FD/session behavior. On non-systemd BLFS, keep the same user/group and filesystem boundaries in the init scripts and launch environment.

## 7. Screen lock and sandboxes

- Set `lock_after` in `[idle]`, and lock with `Super+L` when leaving. MOSS starts the configured locker and never handles the password itself. While the screen is locked, nothing but the locker is drawn or gets input, and if the locker dies, the screen stays locked.
- MOSS cannot keep anybody from switching to another console. Leave no shell logged in there.
- Ending the compositor ends the lock. A shell on another console that stays logged in can do that, so end the login together with the session: `exec moss --mode=gui`.
- Programs in a sandbox that announces itself with `wp_security_context_v1` (Flatpak 1.16 and later) cannot use the protocols for bars, lockers, and input methods. Programs outside of one can, as they could read your files anyway. Keep untrusted programs in a sandbox.
- Leave `allow_input_methods` off unless you need an input method. It lets every program outside a sandbox read and write what is typed.
- The MOSS socket can start programs. It belongs to the session's user alone (mode `0600`). Do not pass `$XDG_RUNTIME_DIR/moss.sock` into a sandbox.

## 8. Verification and roadmap

- Confirm MOSS processes run as the ordinary user: `ps -o user,group,comm -C moss -C moss-hud -C moss-launch -C mossctl`.
- Confirm no MOSS binary has setuid/setgid bits or file capabilities, and verify only the seat service owns privileged device access.
- Test seat loss/reacquisition, compositor restart, and `mossctl quit` from an unprivileged session.
- Test privacy status with missing, malformed, and valid status files; output must contain only the six allowlisted coarse state fields and never provider metadata.
- Test firewall failure behavior in a disposable network namespace: stop Tor, verify direct egress remains blocked; start Tor, verify proxy traffic works; test IPv4, IPv6, and DNS behavior separately.
- Test that a window with a `private` rule is blank in a screenshot, and that a deliberately sensitive title shows up nowhere in the bar or in `mossctl subscribe`.
- Add seccomp/Landlock profiles only after syscall/path observation and regression testing. Store selected build flags and verification artifacts in `moss-ledger`.

Primary references: Linux [capabilities](https://man7.org/linux/man-pages/man7/capabilities.7.html), system service hardening options [systemd.exec](https://man7.org/linux/man-pages/man5/systemd.exec.5.html), nftables [base chain policy](https://wiki.nftables.org/wiki-nftables/index.php/Configuring_chains), and Tor [stream isolation](https://spec.torproject.org/path-spec/stream-isolation.html).
