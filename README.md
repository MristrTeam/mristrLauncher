# MristrLauncher (Rust/Tauri)

This directory is an isolated Tauri 2 migration target. The original Electron project remains unchanged.

## Development

Requirements:

- Rust stable and Cargo
- Node.js 22+ and npm
- Tauri desktop prerequisites for your platform (on Linux: GTK 3, WebKitGTK 4.1, and `pkg-config`)

For Ubuntu/Debian, install the system packages before building:

```sh
sudo apt update
sudo apt install pkg-config libgtk-3-dev libwebkit2gtk-4.1-dev librsvg2-dev build-essential curl wget file libxdo-dev libssl-dev libayatana-appindicator3-dev
```

```sh
npm install
npm run tauri dev
```

Create a production build with `npm run tauri build`.

Rust tests that do not require desktop system libraries can run with:

```sh
cd src-tauri
cargo test --no-default-features
```

## Port status

The existing Svelte UI runs in Tauri. The Rust backend includes settings and session persistence, crack/offline, Microsoft/Xbox, AzAuth, and Yggdrasil authentication. The login screen supports both offline and Yggdrasil login; Yggdrasil uses `https://auth.mristr.fun/api/yggdrasil`. Other included services are AdminTool profile/news/background/maintenance, bootstrap update checks/downloads, statistics, skin/cape management, crash reports, server status, and the Minecraft installation/launch pipeline (including runtime downloads, assets, loader setup, patching, cleanup, and Java process events). Verified bootstrap installation is currently supported only for Linux AppImage builds; other formats fail explicitly.

The original `EML-Lib/` and `EML-Template/` remain available at the workspace root for reference. On Linux, a full desktop build requires GTK 3, WebKitGTK 4.1, librsvg, and `pkg-config`; the Rust library tests can run without those packages.
