#!/usr/bin/env bash
# Signs the two release APKs (arm64, universal) that scripts/android-build.mjs left unsigned, and
# copies them to OUT as FreeDrop_<version>_android-<arm64|universal>.apk.
#
# Key rotation (docs/UPDATER-DESIGN.md 4.3, scheme A): APKs up to 1.1.0 were signed with the
# development machine's debug key. The new release key is its successor through the lineage in
# apps/desktop/src-tauri/gen/android/signing/freedrop.lineage (made once by the owner with
# `apksigner rotate`; certificates only, no private key). Signing with both keys and the lineage
# (`--rotation-min-sdk-version 28`, minSdk is 29) lets installed copies update in place.
#
# Secrets (environment): ANDROID_KEYSTORE_BASE64, ANDROID_KEYSTORE_PASSWORD, ANDROID_KEY_ALIAS,
# ANDROID_OLD_KEYSTORE_BASE64, ANDROID_OLD_KEYSTORE_PASSWORD. When any is missing, or the lineage,
# the APKs are copied unsigned (…-unsigned.apk) with a warning; with RELEASE=true that is an error.
# Writes signed=true|false to $GITHUB_OUTPUT. Needs ANDROID_HOME and BUILD_TOOLS (e.g. 36.0.0).
#
# usage: android-signing.sh OUT   (from the repository root)
set -euo pipefail

out=${1:?output directory}
mkdir -p "$out"
android=apps/desktop/src-tauri/gen/android
lineage=$android/signing/freedrop.lineage
version=$(node -p "require('./apps/desktop/src-tauri/tauri.conf.json').version")
tools="$ANDROID_HOME/build-tools/${BUILD_TOOLS:?}"
# The debug keystore's key, the old signer.
old_alias=androiddebugkey

unsigned() {
  local name=$1
  local found=("$android"/app/build/outputs/apk/"$name"/release/*.apk)
  [[ ${#found[@]} -eq 1 && -f ${found[0]} ]] || { echo "::error::expected one release APK for $name, found: ${found[*]}"; exit 1; }
  echo "${found[0]}"
}

missing=()
for v in ANDROID_KEYSTORE_BASE64 ANDROID_KEYSTORE_PASSWORD ANDROID_KEY_ALIAS ANDROID_OLD_KEYSTORE_BASE64 ANDROID_OLD_KEYSTORE_PASSWORD; do
  [[ -n "${!v:-}" ]] || missing+=("$v")
done
[[ -f "$lineage" ]] || missing+=("$lineage")

if ((${#missing[@]})); then
  why="Missing: ${missing[*]}."
  if [[ "${RELEASE:-}" == "true" ]]; then
    echo "::error title=Android signing::$why A release needs signed APKs (docs/RELEASING.md)."
    exit 1
  fi
  echo "::warning title=Android signing::$why The APKs are unsigned and cannot be installed."
  for name in arm64 universal; do
    cp -v "$(unsigned "$name")" "$out/FreeDrop_${version}_android-${name}-unsigned.apk"
  done
  echo "signed=false" >>"$GITHUB_OUTPUT"
  exit 0
fi

ks="$RUNNER_TEMP/release.keystore"
old="$RUNNER_TEMP/old.keystore"
trap 'rm -f "$ks" "$old" "$RUNNER_TEMP"/*-aligned.apk' EXIT
printf '%s' "$ANDROID_KEYSTORE_BASE64" | base64 -d >"$ks"
printf '%s' "$ANDROID_OLD_KEYSTORE_BASE64" | base64 -d >"$old"

for name in arm64 universal; do
  src=$(unsigned "$name")
  aligned="$RUNNER_TEMP/$name-aligned.apk"
  dest="$out/FreeDrop_${version}_android-${name}.apk"
  # 16 KB pages for the native libraries (Android 15 devices with 16 KB pages).
  "$tools/zipalign" -P 16 -f 4 "$src" "$aligned"
  "$tools/apksigner" sign \
    --ks "$old" --ks-key-alias "$old_alias" --ks-pass env:ANDROID_OLD_KEYSTORE_PASSWORD --key-pass env:ANDROID_OLD_KEYSTORE_PASSWORD \
    --next-signer \
    --ks "$ks" --ks-key-alias "$ANDROID_KEY_ALIAS" --ks-pass env:ANDROID_KEYSTORE_PASSWORD --key-pass env:ANDROID_KEYSTORE_PASSWORD \
    --lineage "$lineage" --rotation-min-sdk-version 28 \
    --out "$dest" "$aligned"
  echo "== $dest"
  "$tools/apksigner" verify --verbose --print-certs "$dest"
  # The lineage inside the APK: the debug certificate first, then the release certificate.
  "$tools/apksigner" lineage --in "$dest" --print-certs
done
echo "signed=true" >>"$GITHUB_OUTPUT"
