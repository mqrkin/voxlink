# VoxLink — Agent Notes

## Versioning Policy
- Keep VoxLink on the **`0.1.xx`** line (`0.1.1`, `0.1.2`, `0.1.3`, ...).
- Do **not** bump to `0.2.0` or `1.0.0` without explicit owner approval.
- Whenever bumping a patch version, keep `Cargo.toml`, `packaging/voxlink.spec`, `packaging/aur/PKGBUILD`, and `CHANGELOG.md` aligned on the same `0.1.xx` version.

## Desktop Notifications
- `DaemonEvent::Toast` carries all levels (`info`, `warn`, `error`) over IPC for GUI/HUD subscribers.
- Desktop D-Bus notifications (`notify-rust`) fire by default on `error` and `warn` (missing mic, dropped ADB mic link, recording/STT/paste failures) and stay quiet on routine `info` toasts unless `VOXLINK_NOTIFY_ALL=1`.
- Set `VOXLINK_NO_NOTIFY=1` (or `DaemonOptions { notify_enabled: false, .. }`) in automated tests so tests never emit real desktop notifications.

## Build, Test & Local Install
- Tests: `cargo test`
- Release build: `cargo build --release`
- Local install: copy `target/release/voxlink` to `~/.local/bin/voxlink` and `systemctl --user restart voxlink.service`.
