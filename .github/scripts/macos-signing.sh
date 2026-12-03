#!/usr/bin/env bash
# Developer ID signing and notarisation for the macOS bundles, used by .github/workflows/bundle.yml.
# What the repository secrets have to contain is in docs/MACOS.md, section 8.
#
#   setup          import the certificate into a throwaway keychain, write the App Store Connect key to a
#                  file and hand APPLE_SIGNING_IDENTITY / APPLE_API_* to the Tauri CLI (through $GITHUB_ENV)
#                  and signed=true to the step outputs. Without the secrets it does nothing, so the build
#                  stays ad-hoc signed.
#   notarize FILE  submit a .dmg (or a bare executable, zipped) to Apple's notary service and wait
#   staple FILE    attach the notarisation ticket
#   sign-cli FILE  sign the `freedrop` command line tool with the hardened runtime
#   verify APP_DMG [CLI]   print codesign / spctl / stapler results for the log, fail if anything is off
#   cleanup        delete the keychain and the key file
set -euo pipefail

keychain="$RUNNER_TEMP/freedrop-signing.keychain-db"
key_dir="$RUNNER_TEMP/freedrop-private-keys"

notary() {
  xcrun notarytool "$@" --key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY" --issuer "$APPLE_API_ISSUER"
}

# Valid (trusted, unexpired) Developer ID Application identities in our keychain.
identities() {
  security find-identity -v -p codesigning "$keychain" | sed -n 's/.*"\(Developer ID Application: .*\)"$/\1/p'
}

setup() {
  local names=(APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD APPLE_API_ISSUER APPLE_API_KEY APPLE_API_PRIVATE_KEY)
  local missing=() name
  for name in "${names[@]}"; do
    [[ -n ${!name:-} ]] || missing+=("$name")
  done
  if ((${#missing[@]} == ${#names[@]})); then
    echo "No Apple signing secrets: the packages stay ad-hoc signed and are not notarised."
    return
  fi
  if ((${#missing[@]})); then
    echo "::warning title=macOS signing::Secrets ${missing[*]} are missing, so the packages stay ad-hoc signed and are not notarised (docs/MACOS.md, section 8)."
    return
  fi

  # The certificate goes into a keychain of its own, unlocked for the length of the job.
  local password certificate
  password=$(openssl rand -base64 24)
  certificate="$RUNNER_TEMP/freedrop-certificate.p12"
  security create-keychain -p "$password" "$keychain"
  security set-keychain-settings -lut 21600 "$keychain"
  security unlock-keychain -p "$password" "$keychain"
  printf '%s' "$APPLE_CERTIFICATE" | base64 --decode >"$certificate"
  security import "$certificate" -k "$keychain" -f pkcs12 -P "$APPLE_CERTIFICATE_PASSWORD" \
    -T /usr/bin/codesign -T /usr/bin/security
  rm -f "$certificate"
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" >/dev/null
  # codesign looks for identities in the user's keychain search list.
  local others
  others=$(security list-keychains -d user | tr -d '"')
  # shellcheck disable=SC2086
  security list-keychains -d user -s "$keychain" $others

  # The identity is only valid with Apple's intermediate certificate, which the runner image usually has.
  if [[ -z $(identities) ]]; then
    echo "No valid Developer ID Application identity yet: adding Apple's Developer ID intermediate certificate."
    curl -fsSL https://www.apple.com/certificateauthority/DeveloperIDG2CA.cer -o "$RUNNER_TEMP/DeveloperIDG2CA.cer"
    security import "$RUNNER_TEMP/DeveloperIDG2CA.cer" -k "$keychain"
  fi
  security find-identity -v -p codesigning "$keychain"

  local identity=${APPLE_SIGNING_IDENTITY:-}
  if [[ -z $identity ]]; then
    identity=$(identities | head -n 1)
    if [[ -z $identity ]]; then
      echo "::error title=macOS signing::APPLE_CERTIFICATE holds no valid \"Developer ID Application\" certificate with its private key."
      return 1
    fi
  elif ! security find-identity -v -p codesigning "$keychain" | grep -qF "$identity"; then
    echo "::error title=macOS signing::APPLE_SIGNING_IDENTITY does not match the certificate in APPLE_CERTIFICATE."
    return 1
  fi
  echo "Signing as: $identity"

  # The Tauri CLI wants the App Store Connect key as a file.
  mkdir -p "$key_dir"
  chmod 700 "$key_dir"
  local key_path="$key_dir/AuthKey_$APPLE_API_KEY.p8"
  printf '%s\n' "$APPLE_API_PRIVATE_KEY" >"$key_path"
  chmod 600 "$key_path"

  # Only now, with everything in place, switch the following steps over to signing: the Tauri CLI signs
  # with APPLE_SIGNING_IDENTITY (overriding "-" in tauri.macos.conf.json), and notarises and staples the
  # app when APPLE_API_KEY, APPLE_API_ISSUER and APPLE_API_KEY_PATH are set.
  {
    echo "APPLE_SIGNING_IDENTITY=$identity"
    echo "APPLE_API_KEY=$APPLE_API_KEY"
    echo "APPLE_API_ISSUER=$APPLE_API_ISSUER"
    echo "APPLE_API_KEY_PATH=$key_path"
  } >>"$GITHUB_ENV"
  echo "signed=true" >>"$GITHUB_OUTPUT"
}

notarize() {
  local file=$1 upload=$1 result status id
  if [[ $file != *.dmg ]]; then
    # A bare executable is submitted in a zip; there is nothing to staple the ticket to, so Gatekeeper
    # looks it up online.
    upload="$RUNNER_TEMP/$(basename "$file")-notarize.zip"
    ditto -c -k --keepParent "$file" "$upload"
  fi
  echo "Submitting $(basename "$file") for notarisation"
  result=$(notary submit "$upload" --wait --timeout 30m --output-format json) || true
  echo "$result"
  status=$(jq -r '.status // empty' <<<"$result" 2>/dev/null || true)
  id=$(jq -r '.id // empty' <<<"$result" 2>/dev/null || true)
  if [[ $status != Accepted ]]; then
    [[ -z $id ]] || notary log "$id" || true
    echo "::error title=macOS notarisation::$(basename "$file"): ${status:-submission failed}"
    return 1
  fi
}

staple() {
  xcrun stapler staple "$1"
}

sign-cli() {
  codesign --force --timestamp --options runtime --identifier app.freedrop.cli \
    --sign "$APPLE_SIGNING_IDENTITY" "$1"
}

# Hardened runtime on, Developer ID authority, secure timestamp.
check-signature() {
  local details
  details=$(codesign -dv --verbose=4 "$1" 2>&1)
  echo "$details"
  grep -q 'flags=.*(runtime)' <<<"$details" || { echo "::error::$1: hardened runtime is off"; return 1; }
  grep -q '^Authority=Developer ID Application:' <<<"$details" || { echo "::error::$1: not signed with Developer ID"; return 1; }
  grep -q '^Timestamp=' <<<"$details" || { echo "::error::$1: no secure timestamp"; return 1; }
}

verify() {
  local dmg=$1 cli=${2:-} mount="$RUNNER_TEMP/freedrop-dmg" app executable
  echo "::group::Disk image $(basename "$dmg")"
  check-signature "$dmg"
  spctl -a -vv -t open --context context:primary-signature "$dmg"
  xcrun stapler validate "$dmg"
  echo "::endgroup::"

  # Check the app as users get it: from the disk image.
  hdiutil attach -nobrowse -readonly -mountpoint "$mount" "$dmg" >/dev/null
  app=$(find "$mount" -maxdepth 1 -name '*.app' | head -n 1)
  echo "::group::$(basename "$app") in the disk image"
  check-signature "$app"
  for executable in "$app"/Contents/MacOS/*; do
    check-signature "$executable"
  done
  echo "Entitlements:"
  codesign -d --entitlements - --xml "$app" | plutil -p -
  codesign --verify --deep --strict --verbose=2 "$app"
  spctl -a -vv -t exec "$app"
  xcrun stapler validate "$app"
  echo "::endgroup::"
  hdiutil detach "$mount" -quiet

  if [[ -n $cli ]]; then
    echo "::group::Command line tool $(basename "$cli")"
    check-signature "$cli"
    codesign --verify --strict --verbose=2 "$cli"
    # A bare executable cannot carry a stapled ticket: ask Apple whether it is notarised.
    codesign --verify --check-notarization -R=notarized --verbose=2 "$cli"
    echo "::endgroup::"
  fi
}

cleanup() {
  security delete-keychain "$keychain" 2>/dev/null || true
  rm -rf "$key_dir" "$RUNNER_TEMP/freedrop-certificate.p12"
}

command=${1:?usage: macos-signing.sh setup|notarize|staple|sign-cli|verify|cleanup}
shift
case $command in
  setup | notarize | staple | sign-cli | verify | cleanup) "$command" "$@" ;;
  *) echo "unknown command: $command" >&2; exit 2 ;;
esac
