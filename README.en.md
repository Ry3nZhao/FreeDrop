<p align="center">
  <img src="docs/images/icon.png" width="96" alt="FreeDrop icon">
</p>

<h1 align="center">FreeDrop</h1>

<p align="center">
  AirDrop-style file sharing between Windows, Linux and Android, plus a shared clipboard across your own devices.<br>
  Devices find each other on the local network and connect directly — no server, no account.
</p>

<p align="center">
  <a href="https://github.com/Ry3nZhao/FreeDrop/actions/workflows/ci.yml"><img src="https://github.com/Ry3nZhao/FreeDrop/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-GPL--3.0--only-blue" alt="License: GPL-3.0-only"></a>
</p>

<p align="center"><a href="README.md">中文</a> · <b>English</b></p>

<p align="center">
  <img src="docs/images/desktop-nearby.png" width="270" alt="Desktop: nearby devices">
  &nbsp;
  <img src="docs/images/desktop-nearby-dark.png" width="270" alt="Desktop: dark theme">
  &nbsp;
  <img src="docs/images/android-nearby.png" width="250" alt="Android: picking a device after sharing from another app">
</p>

<p align="center"><sub>Screenshots are from the UI's demo mode (fake devices). The UI is currently in Chinese and English.</sub></p>

> The main documentation (README, protocol, Android notes) is written in Chinese. This page is a short overview;
> issues and pull requests in English are welcome.

## Features

- **Send files, folders and text** — drop files on a device (desktop) or share into FreeDrop from any app (Android).
- **"My devices"** — pair two devices once with a six-digit code; after that transfers between them need no confirmation and they share a clipboard.
- **Shared clipboard** — copy on one device, paste on another. Text and images; content marked "do not sync" (passwords from password managers) stays local.
- **Three visibility levels** — receiving off, my devices only, everyone (falls back after 10 minutes). Unpaired, nobody can see you by default.
- **Strangers need approval** — nothing from a device that is not yours touches the disk before you accept it.
- **Direct and encrypted** — QUIC + TLS 1.3 with self-generated device keys; every transfer is checked as a whole.
- **Update checks** — asked on first start. If you agree, FreeDrop reads public version information from github.com at most once a day and uploads nothing; a new version is installed only if its signature checks out. You can turn it off in Settings. "Report a problem" only opens a prefilled GitHub issue page in your browser; submitting it is up to you.
- **Resumable** — if a transfer is interrupted (network gone, the other side quit), sending the same files again continues where it stopped; a file changed in between is sent again in full.
- **Optional Bluetooth LE discovery** (Windows, Linux, macOS, Android) — see nearby devices over Bluetooth; they are then asked for their network address over a short GATT connection.

## How it works

Discovery (mDNS, Bluetooth LE) and transport (QUIC) are pluggable backends behind the `Discovery` / `Transport`
traits; the core library (`crates/freedrop-core`) depends on no UI or network library. The protocol is FreeDrop's
own and does not interoperate with AirDrop — see [docs/PROTOCOL.md](docs/PROTOCOL.md).

| Platform | Form | Status |
|----------|------|--------|
| Windows | desktop app, CLI | verified on real hardware |
| Android | app (same code base as the desktop app) | verified on a Xiaomi 15S Pro (HyperOS); see [docs/ANDROID.md](docs/ANDROID.md) |
| Linux | CLI; desktop app | CLI and clipboard backends (X11, Wayland data-control) implemented; desktop app not yet verified |
| macOS | desktop app, CLI | implemented (clipboard, Bluetooth discovery), built in CI only, not yet tested on a Mac; see [docs/MACOS.md](docs/MACOS.md) |

## Quick start

Desktop app (needs Rust, Node.js and pnpm):

```sh
cd apps/desktop
pnpm install
cargo tauri dev
```

Just the UI on demo data, no Rust needed: `pnpm dev`, then open `http://127.0.0.1:1420`.

Core library and command line tool:

```sh
cargo build --workspace
cargo test --workspace
cargo build --release -p freedrop-cli      # target/release/freedrop(.exe)
```

Rust 1.89 or newer; on Windows the MSVC build tools, on Linux a C compiler.

## Not there yet

Devices that share no network make a Wi-Fi Direct network between them, but only Android can join one and Linux and macOS have no backend, so this works from a phone to a Windows computer and between phones; it has not been tried end to end on real devices yet.
Resuming transfers, IPv6 (tested over loopback only) and Bluetooth discovery on macOS have not been tested on real devices yet. Bluetooth discovery on Linux has been tested with Windows in both directions and from a phone to Linux; Linux discovering a phone is untested, because the phone's signal at the test laptop was too weak for a meaningful test (see `docs/PROTOCOL.md` 11.4).
The device key is encrypted at rest (DPAPI, current user) on Windows only; on Linux, macOS and Android it is a plain file protected by file permissions. Key files written by earlier versions are converted to the current format on start, keeping the identity and the pairings.
When a downloaded AppImage is run on Linux, FreeDrop writes a menu entry (`FreeDrop.desktop`) and icons into `~/.local/share`, because on Wayland the window icon comes from that entry. Nothing is written when the deb or rpm package is installed; once the AppImage is deleted the entry is hidden, but the files stay until removed by hand.
More in the "现状与限制" section of [README.md](README.md) and in the protocol document's security notes.

## Contributing

Bug reports, real-device test results (especially other phones and Linux desktops), docs and code are all welcome.
Please read [CONTRIBUTING.md](CONTRIBUTING.md); report security issues privately as described in [SECURITY.md](SECURITY.md);
see the [Code of Conduct](CODE_OF_CONDUCT.md).

## License

Licensed under the [GNU General Public License, version 3](LICENSE) (GPL-3.0-only).

The keyboard built into the Android app uses the dictionaries of [rime-ice](https://github.com/iDvel/rime-ice)
(GPL-3.0-only); see [NOTICE](NOTICE) for sources and third-party licenses.
