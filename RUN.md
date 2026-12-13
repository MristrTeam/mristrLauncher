# Running and building MristrLauncher

Run commands from the `launcher/` directory.

## Development

Install the JavaScript dependencies once:

```sh
npm install
```

Start the Tauri app in development mode:

```sh
npm run tauri -- dev
```

The command starts Vite and opens the desktop app. On Linux, install the system prerequisites listed in [README.md](./README.md) first.

## Production build

Build for the current machine's platform:

```sh
npm run tauri -- build
```

The build runs the frontend build automatically. Bundles are written under `src-tauri/target/release/bundle/`.

Build for a specific Rust target by passing its triple:

```sh
npm run tauri -- build --target x86_64-unknown-linux-gnu
npm run tauri -- build --target x86_64-pc-windows-msvc
npm run tauri -- build --target x86_64-apple-darwin
```

Cross-compilation requires the Rust target and that platform's native build and packaging tools. Windows MSVC builds need a Windows/MSVC environment; macOS builds need macOS and Xcode. For the most reliable result, build natively on each target operating system. Tauri's configured bundle targets are `all`, but this does not remove platform toolchain requirements.

## Rust tests

From `launcher/`:

```sh
cd src-tauri
cargo test --features desktop
```