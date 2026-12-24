#!/usr/bin/env node
// Writes the update manifests for a release (docs/UPDATER-DESIGN.md 2.3, 3.1):
//
//   latest.json          desktop, the tauri-plugin-updater format
//   latest-android.json  Android, FreeDrop's own format (version_code, one entry per APK)
//
// from the release's files in --dir: every installer and its updater signature (<file>.sig, made by
// `tauri build` or `tauri signer sign --app-version`). Each signature must be bound to --version
// (its trusted comment holds "version:<version>"); anything missing or bound to another version
// stops the release. The manifests come out unsigned: the workflow signs them next
// (`tauri signer sign --app-version`), and the app accepts them only with that signature.
//
// usage: node make-update-manifest.mjs --dir dist --version 1.2.0 [--notes-file notes.md]

import { createHash } from 'node:crypto'
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

const REPO = 'Ry3nZhao/FreeDrop'
const MIN_SDK = 29

function fail(message) {
  console.error(`make-update-manifest: ${message}`)
  process.exit(1)
}

const args = process.argv.slice(2)
function option(name) {
  const i = args.indexOf(name)
  return i >= 0 ? args[i + 1] : undefined
}
const dir = option('--dir') ?? fail('--dir is required')
const version = option('--version') ?? fail('--version is required')
const notesFile = option('--notes-file')

// Same rule as apps/desktop/scripts/android-build.mjs and src-tauri/src/update/verify.rs.
function versionCode(v) {
  const m = /^(\d+)\.(\d+)\.(\d+)(?:-pre\.([1-8]))?$/.exec(v)
  if (!m) return null
  const [major, minor, patch] = [Number(m[1]), Number(m[2]), Number(m[3])]
  if (minor > 999 || patch > 99) return null
  return major * 1_000_000 + minor * 1_000 + patch * 10 + (m[4] ? Number(m[4]) : 9)
}
const code = versionCode(version) ?? fail(`version "${version}" does not fit X.Y.Z or X.Y.Z-pre.N (N = 1..8)`)

const files = readdirSync(dir)
const url = (name) => `https://github.com/${REPO}/releases/download/v${version}/${encodeURIComponent(name)}`

/** The one file matching `pattern`, with its signature checked for the version. */
function find(pattern, what) {
  const matches = files.filter((f) => pattern.test(f))
  if (matches.length !== 1) fail(`${what}: expected one file matching ${pattern}, found ${matches.length} (${matches.join(', ')})`)
  const name = matches[0]
  const sigPath = join(dir, `${name}.sig`)
  if (!existsSync(sigPath)) fail(`${what}: ${name}.sig is missing`)
  const signature = readFileSync(sigPath, 'utf8').trim()
  // A .sig file is the minisign signature, base64-encoded; its trusted comment is signed, too.
  const text = Buffer.from(signature, 'base64').toString('utf8')
  const comment = /^trusted comment: (.*)$/m.exec(text)?.[1] ?? fail(`${name}.sig: no trusted comment`)
  const fields = Object.fromEntries(comment.split('\t').map((f) => [f.slice(0, f.indexOf(':')), f.slice(f.indexOf(':') + 1)]))
  if (fields.version !== version) fail(`${name}.sig is bound to version "${fields.version ?? ''}", not ${version}`)
  const data = readFileSync(join(dir, name))
  return {
    name,
    signature,
    size: statSync(join(dir, name)).size,
    sha256: createHash('sha256').update(data).digest('hex'),
    fileField: fields.file,
  }
}

const v = version.replace(/\./g, '\\.')
const nsis = find(new RegExp(`^FreeDrop_${v}_x64-setup\\.exe$`), 'Windows NSIS')
const msi = find(new RegExp(`^FreeDrop_${v}_x64_[A-Za-z-]+\\.msi$`), 'Windows MSI')
const appimage = find(new RegExp(`^FreeDrop_${v}_amd64\\.AppImage$`), 'Linux AppImage')
const deb = find(new RegExp(`^FreeDrop_${v}_amd64\\.deb$`), 'Linux deb')
const macArm = find(new RegExp(`^FreeDrop_${v}_aarch64\\.app\\.tar\\.gz$`), 'macOS Apple Silicon')
const macUniversal = find(new RegExp(`^FreeDrop_${v}_universal\\.app\\.tar\\.gz$`), 'macOS universal')
const apkArm = find(new RegExp(`^FreeDrop_${v}_android-arm64\\.apk$`), 'Android arm64')
const apkUniversal = find(new RegExp(`^FreeDrop_${v}_android-universal\\.apk$`), 'Android universal')

// The app checks an APK's signed file name against the name in its address (verify.rs, verify_apk).
for (const apk of [apkArm, apkUniversal]) {
  if (apk.fileField !== apk.name) fail(`${apk.name}.sig was made for "${apk.fileField}"`)
}

let notes = ''
if (notesFile && existsSync(notesFile)) {
  // The app shows a few lines; the release page has the rest.
  notes = readFileSync(notesFile, 'utf8').split('\n').map((l) => l.trimEnd()).filter(Boolean).slice(0, 12).join('\n')
}
const pubDate = new Date().toISOString().replace(/\.\d+Z$/, 'Z')
const entry = (f) => ({ url: url(f.name), signature: f.signature })

// Keys: "{os}-{arch}-{installer}" first, then "{os}-{arch}" (tauri-plugin-updater). The plain keys
// point at the default installer of each platform. macOS is listed for later: 1.x only offers the
// download there (docs/UPDATER-DESIGN.md 2.5).
const desktop = {
  version,
  notes,
  pub_date: pubDate,
  platforms: {
    'windows-x86_64-nsis': entry(nsis),
    'windows-x86_64-msi': entry(msi),
    'windows-x86_64': entry(nsis),
    'linux-x86_64-appimage': entry(appimage),
    'linux-x86_64-deb': entry(deb),
    'linux-x86_64': entry(appimage),
    'darwin-aarch64': entry(macArm),
    'darwin-x86_64': entry(macUniversal),
  },
}

const apkEntry = (abi, f) => ({ abi, url: url(f.name), size: f.size, sha256: f.sha256, signature: f.signature })
const android = {
  version,
  version_code: code,
  min_sdk: MIN_SDK,
  notes,
  pub_date: pubDate,
  apks: [apkEntry('arm64-v8a', apkArm), apkEntry('universal', apkUniversal)],
}

writeFileSync(join(dir, 'latest.json'), `${JSON.stringify(desktop, null, 2)}\n`)
writeFileSync(join(dir, 'latest-android.json'), `${JSON.stringify(android, null, 2)}\n`)
console.log(`latest.json and latest-android.json for ${version} (versionCode ${code}) written to ${dir}`)
