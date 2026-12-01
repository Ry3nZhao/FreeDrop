# FreeDrop app (desktop and Android)

One Tauri 2 project for Windows, Linux and Android (the directory keeps its original name).
Android specifics - structure, build, permissions, clipboard - are in [`docs/ANDROID.md`](../../docs/ANDROID.md).

Tauri 2 + Vue 3 + TypeScript + Vite. Inside the Tauri window it runs on the real core library
(`crates/freedrop-core` + `crates/freedrop-net`, linked as path dependencies); in a plain browser (`pnpm dev`) it runs on fake data.

## Run

```powershell
pnpm install
cargo tauri dev        # desktop window on the real core (first build is slow)
pnpm dev               # browser only, http://127.0.0.1:1420 — same UI on MockBackend (fake data + demo panel)
pnpm typecheck         # vue-tsc
pnpm build             # typecheck + production frontend build into dist/
cargo tauri build      # installers (msi + nsis) in src-tauri/target/release/bundle
```

`cargo tauri dev/build` start Vite through `node ./node_modules/vite/bin/vite.js`, so they do not need `pnpm` on PATH.

Android (needs `JAVA_HOME`, `ANDROID_HOME`, the NDK and the four Rust Android targets):

```powershell
node scripts/android-build.mjs                     # universal debug APK (four ABIs)
node scripts/android-build.mjs --targets aarch64   # arm64 only
node scripts/android-build.mjs --check             # cargo check for the four targets
```

The script exists because `cargo tauri android build` symlinks the native library into the Gradle project, which
Windows refuses without Developer Mode; it copies instead. With Developer Mode (or on Linux/macOS) the Tauri CLI works too.
The APK lands in `src-tauri/gen/android/app/build/outputs/apk/`. `pnpm dev` with `?platform=android` in the URL
previews the Android variant of the UI on fake data.

## Backends

The UI only talks to the `Backend` interface (`src/backend/backend.ts`); `src/backend/index.ts` picks the implementation:

| Backend | Used when | What it does |
| --- | --- | --- |
| `TauriBackend` | inside the Tauri window (default) | `invoke`s the Rust commands of the same name (snake_case) and listens to the events of the same name. |
| `MockBackend` | plain browser (default) | Simulated devices, requests, progress, pairing. Shows the demo panel (flask button). |

Force one with `VITE_FREEDROP_BACKEND=mock|tauri` (see `.env`) or `?backend=mock` in the URL, e.g.
`$env:VITE_FREEDROP_BACKEND = 'mock'; cargo tauri dev` shows the Tauri window on fake data.

## Rust side (`src-tauri/src`)

- `lib.rs` — starts the core node (data dir = Tauri app data dir), plugins (single instance, autostart, dialog, notification, opener), close-to-tray.
  On Android the node is started by the application class instead and outlives the window.
- `android.rs` — Android only: the JNI bridge to the Kotlin side in `gen/android` (foreground service, notifications,
  MediaStore, clipboard, Shizuku), see `docs/ANDROID.md`.
- `commands.rs` — every UI command, a thin adapter over `freedrop_core::Node`. `model.rs` converts the core's snake_case model to the UI's camelCase
  shapes (`src/backend/types.ts`); `error.rs` turns core errors into `{ code, message }` rejections which the UI shows translated.
- `events.rs` — forwards the core event stream to the four contract events + `visibility_changed`, keeps the tray in sync, raises system
  notifications (incoming request / received) while the window is not in front.
- `tray.rs` — open window, visibility (off / my devices / everyone), quit; the one-time "still running in the notification area" notice on first close.
- `win_theme.rs` — Windows only: Mica backdrop behind the transparent window (`tauri.windows.conf.json`) and the user's accent palette (`get_system_theme`).

Development overrides (environment variables, all optional):

| Variable | Effect |
| --- | --- |
| `FREEDROP_DATA_DIR` | use this data directory instead of the app data directory (identity, pairing, settings live there; one instance per directory) |
| `FREEDROP_PORT` | UDP port for QUIC (default: any free port) |
| `FREEDROP_DOWNLOAD_DIR` | set (and persist) the download directory |
| `FREEDROP_THEME` | desktop: `light` or `dark` forces the window theme (screenshots of both looks without touching the system setting) |

Language is stored in `ui.json` next to the core's files; device name, download directory and clipboard switch are the core's settings;
"launch at startup" is the OS login item (HKCU Run key on Windows, started with `--minimized` so it stays in the tray).

## Trying it against the command line

Start the app, then in another terminal run the CLI as "another device" (different data dir, see the root `README.md`):

```powershell
target\release\freedrop.exe --data-dir $env:TEMP\fd\b --download-dir $env:TEMP\fd\b-dl --name Beta --port 47002 run --visibility everyone
```

## Demo controls (mock only)

The flask button opens a panel to bring devices online/offline, trigger incoming requests from my device / a contact / a stranger,
choose how the next send ends (accept / decline / fail midway), and fast-forward the "everyone" window or the pairing code.
Pairing in the mock: enter `246810` to succeed, `111111` to time out, anything else is a wrong code. `?auto=0` turns off the random simulation.

## Layout

- `src/backend/` — types, `Backend` interface, `MockBackend`, `TauriBackend`
- `src/stores/app.ts` — state built on top of `Backend` (events -> reactive state)
- `src/platform/dnd.ts` — file drag & drop (Tauri native drop events inside the app, HTML5 events in a browser)
- `src/platform/back.ts` — Android back gesture (sheets and tabs push a history entry)
- `src/components/AndroidSetup.vue` — Android permissions, battery optimisation and Shizuku status
- `src/views/`, `src/components/` — UI; they never import mock code
- `src/i18n/` — `zh-CN` and `en`
- `src-tauri/` — Rust shell; `src-tauri/gen/android/` — the Android project (manifest, Kotlin sources, Gradle), maintained by hand
- `scripts/android-build.mjs` — Android build without symlinks

## Windows 11 look

On Windows the UI switches to a Fluent theme (`src/styles/fluent.css`, enabled by `src/platform/fluent.ts` when
`get_platform` returns `windows`): Mica behind the window (solid fallback on Windows 10), the system accent colour,
Segoe UI Variable, a NavigationView-style pane on the left (icons only below 640 px), Settings-style cards,
ContentDialog-style dialogs, light/dark following the system. Every rule is scoped under `html.fluent`, so Linux and
Android keep the look in `global.css`. Preview it in a browser on fake data with `?platform=windows` (add `&auto=0`
to keep the demo devices from fading).

The window is wider on Windows (`tauri.windows.conf.json` overrides the window entry of `tauri.conf.json`).
