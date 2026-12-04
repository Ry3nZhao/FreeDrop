#!/usr/bin/env bash
# Updater signatures for the bundle workflow (docs/UPDATER-DESIGN.md 2.4).
#
#   setup               writes enabled=true to $GITHUB_OUTPUT when TAURI_SIGNING_PRIVATE_KEY is set and
#                       tauri.conf.json has the public key; otherwise warns, or fails when RELEASE=true
#   sign-missing DIR    signs every installer in DIR that has no <file>.sig yet, bound to the version
#                       in tauri.conf.json (`tauri signer sign --app-version`); needs
#                       TAURI_SIGNING_PRIVATE_KEY and TAURI_SIGNING_PRIVATE_KEY_PASSWORD
#
# Run from the repository root. Never prints the key.
set -euo pipefail

conf=apps/desktop/src-tauri/tauri.conf.json

case "${1:-}" in
  setup)
    pubkey=$(node -p "require('./$conf').plugins?.updater?.pubkey ?? ''")
    if [[ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" && -n "$pubkey" ]]; then
      echo "enabled=true" >>"$GITHUB_OUTPUT"
      exit 0
    fi
    if [[ -z "$pubkey" ]]; then
      why="plugins.updater.pubkey in tauri.conf.json is empty."
    else
      why="The TAURI_SIGNING_PRIVATE_KEY secret is not set."
    fi
    if [[ "${RELEASE:-}" == "true" ]]; then
      echo "::error title=Updater signing::$why A release needs updater signatures (docs/RELEASING.md)."
      exit 1
    fi
    echo "::warning title=Updater signing::$why The packages are built without updater signatures."
    ;;
  sign-missing)
    dir=${2:?directory}
    version=$(node -p "require('./$conf').version")
    shopt -s nullglob
    for f in "$dir"/*.exe "$dir"/*.msi "$dir"/*.AppImage "$dir"/*.deb "$dir"/*.rpm "$dir"/*.app.tar.gz "$dir"/*.apk; do
      [[ -f "$f.sig" ]] && continue
      case "$f" in *-unsigned.apk) continue ;; esac
      echo "updater signature for $(basename "$f") (version $version)"
      npx --yes @tauri-apps/cli@^2 signer sign --app-version "$version" "$f" >/dev/null
      [[ -f "$f.sig" ]] || { echo "::error::no signature written for $f"; exit 1; }
    done
    ;;
  *)
    echo "usage: $0 setup | sign-missing DIR" >&2
    exit 2
    ;;
esac
