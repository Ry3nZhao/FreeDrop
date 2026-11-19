# FreeDrop desktop UI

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
- `commands.rs` — every UI command, a thin adapter over `freedrop_core::Node`. `model.rs` converts the core's snake_case model to the UI's camelCase
  shapes (`src/backend/types.ts`); `error.rs` turns core errors into `{ code, message }` rejections which the UI shows translated.
- `events.rs` — forwards the core event stream to the four contract events + `visibility_changed`, keeps the tray in sync, raises system
  notifications (incoming request / received) while the window is not in front.
- `tray.rs` — open window, visibility (off / my devices / everyone), quit.

Development overrides (environment variables, all optional):

| Variable | Effect |
| --- | --- |
| `FREEDROP_DATA_DIR` | use this data directory instead of the app data directory (identity, pairing, settings live there; one instance per directory) |
| `FREEDROP_PORT` | UDP port for QUIC (default: any free port) |
| `FREEDROP_DOWNLOAD_DIR` | set (and persist) the download directory |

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
- `src/views/`, `src/components/` — UI; they never import mock code
- `src/i18n/` — `zh-CN` and `en`
- `src-tauri/` — Rust shell
