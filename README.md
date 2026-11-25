# WireProxy GUI Manager (Rust) `v0.1.0`

Native Rust desktop application (built with `egui` / `eframe`) to manage WireGuard profiles and spawn local SOCKS5/HTTP proxies via [WireProxy](https://github.com/octeep/wireproxy).

Ported from the Python/PyQt6 implementation in `wireproxy-gui/`.

## Features

- **Native single-binary `.exe`**: Zero Python/Qt runtime dependencies.
- **Profile management**: Auto-scan `profiles/`, import `.conf`, edit/rename, multi-select delete (`Delete` key or context menu).
- **Drag & Drop & Clipboard**:
  - Drag & drop `.conf` files or QR code images (`.png`, `.jpg`, `.jpeg`, `.bmp`, `.webp`, `.svg`).
  - Import `wireguard://` URLs, HTTP(S) config URLs, or raw WireGuard configs from clipboard.
- **Connection control**:
  - Auto-pick free port (`60000–65535`), pick from port limit submenu, or enter a custom port (with port-override confirmation).
  - Concurrent **Auto-connect up to limit** and **Auto-connect from here** (up to 4 workers).
  - Switch between **SOCKS5** and **HTTP** proxy modes.
- **GeoIP**: Asynchronous host location & ZIP lookup via `ip-api.com`.
- **Logging & State**:
  - Fully compatible with `state.json` (schema v3, auto-migrates older versions with backup).
  - Rotating app logs (`logs/app.log`) and per-profile WireProxy logs (`logs/wireproxy_<name>.log`).

## Build & Run

```powershell
# Run in debug mode
cargo run

# Build optimized release binary (target\release\wireproxy-gui.exe)
cargo build --release

# Run unit tests
cargo test
```

## Migrating existing data from `wireproxy-gui/`

If you already have profiles and state in `wireproxy-gui/`, copy `wireproxy-gui\profiles\` and `wireproxy-gui\state.json` to this root directory (or next to `wireproxy-gui.exe`).

## Auto Release (GitHub Actions)

Workflow only runs on demand (not on normal code pushes):
- Push a version tag (e.g. `git tag v0.1.0 && git push origin v0.1.0`) to create a versioned GitHub Release with `wireproxy-gui-windows-x86_64.exe`, `SHA256SUMS.txt`, and auto-generated release notes.
- Or trigger manually from GitHub **Actions → Release → Run workflow** to update the **`latest`** Release.
