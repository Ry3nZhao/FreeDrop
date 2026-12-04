#!/usr/bin/env node
// Builds the Android app without the Tauri CLI's "symlink the .so into jniLibs" step.
//
// `cargo tauri android build` links target/<triple>/<profile>/lib*.so into
// gen/android/app/src/main/jniLibs with a symbolic link, which Windows only allows in
// Developer Mode (or elevated). This script does the same work with a plain copy:
//
//   1. builds the frontend (type check + vite build),
//   2. cross-compiles the Rust library for every requested target with the NDK toolchain, and the
//      keyboard's own small library (crates/freedrop-ime-android -> libfreedrop_ime.so, loaded only
//      by the :ime process),
//   3. copies the libraries into jniLibs/<abi>/ (release: the keyboard library's symbols are kept
//      in target/android-symbols/<abi>/ for reading crash reports, the copy in the APK is stripped),
//   4. builds the keyboard's dictionary layers (rime-ice, pinned in
//      crates/freedrop-ime/dict/source.json) into gen/android/app/src/main/assets/ime/
//      base.lex, ext.lex and tencent.lex (docs/IME-DESIGN.md, section 3),
//   5. writes app/tauri.properties (versionName, and versionCode by the rule below),
//   6. runs Gradle with -PfreedropPrebuiltRust=true so its Rust task does nothing.
//
// The release APK comes out unsigned (app-<flavor>-release-unsigned.apk): the release workflow
// signs it with apksigner, with the key rotation lineage (docs/UPDATER-DESIGN.md, 4.3).
//
// usage: node scripts/android-build.mjs [--release] [--targets aarch64,armv7,i686,x86_64]
//                                       [--check] [--no-frontend] [--no-dict] [--no-gradle]
//   --check   only `cargo check` the targets (no frontend, no Gradle)
//
// Needs JAVA_HOME and ANDROID_HOME; NDK_HOME is optional (newest NDK under ANDROID_HOME/ndk).

import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { copyFileSync, existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const appDir = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const tauriDir = join(appDir, 'src-tauri')
const androidDir = join(tauriDir, 'gen', 'android')
const repoDir = resolve(appDir, '..', '..')
const isWindows = process.platform === 'win32'

const TARGETS = {
  aarch64: { triple: 'aarch64-linux-android', clang: 'aarch64-linux-android', abi: 'arm64-v8a', arch: 'arm64' },
  armv7: { triple: 'armv7-linux-androideabi', clang: 'armv7a-linux-androideabi', abi: 'armeabi-v7a', arch: 'arm' },
  i686: { triple: 'i686-linux-android', clang: 'i686-linux-android', abi: 'x86', arch: 'x86' },
  x86_64: { triple: 'x86_64-linux-android', clang: 'x86_64-linux-android', abi: 'x86_64', arch: 'x86_64' },
}

function fail(message) {
  console.error(`android-build: ${message}`)
  process.exit(1)
}

const args = process.argv.slice(2)
const flag = (name) => args.includes(name)
function option(name, fallback) {
  const i = args.indexOf(name)
  return i >= 0 && args[i + 1] ? args[i + 1] : fallback
}
const release = flag('--release')
const checkOnly = flag('--check')
const profile = release ? 'release' : 'debug'
const names = option('--targets', Object.keys(TARGETS).join(',')).split(',').filter(Boolean)
for (const name of names) if (!TARGETS[name]) fail(`unknown target "${name}" (use ${Object.keys(TARGETS).join(', ')})`)

function run(command, commandArgs, options = {}) {
  console.log(`\n> ${command} ${commandArgs.join(' ')}`)
  // .cmd/.bat files need a shell on Windows.
  const batch = isWindows && /\.(cmd|bat)$/i.test(command)
  const result = batch
    ? spawnSync(process.env.ComSpec ?? 'cmd.exe', ['/d', '/c', command, ...commandArgs], { stdio: 'inherit', ...options })
    : spawnSync(command, commandArgs, { stdio: 'inherit', ...options })
  if (result.error) fail(`cannot run ${command}: ${result.error.message}`)
  if (result.status !== 0) fail(`${command} exited with ${result.status}`)
}

// ------------------------------------------------------------------ configuration

const config = JSON.parse(readFileSync(join(tauriDir, 'tauri.conf.json'), 'utf8'))
const androidConfigPath = join(tauriDir, 'tauri.android.conf.json')
const androidConfig = existsSync(androidConfigPath) ? JSON.parse(readFileSync(androidConfigPath, 'utf8')) : {}
const identifier = androidConfig.identifier ?? config.identifier
const minSdk = androidConfig.bundle?.android?.minSdkVersion ?? config.bundle?.android?.minSdkVersion ?? 24
const cargoToml = readFileSync(join(tauriDir, 'Cargo.toml'), 'utf8')
const libName = /\[lib\][^[]*?name\s*=\s*"([^"]+)"/s.exec(cargoToml)?.[1] ?? fail('no [lib] name in Cargo.toml')

const androidHome = process.env.ANDROID_HOME ?? process.env.ANDROID_SDK_ROOT ?? fail('ANDROID_HOME is not set')
function findNdk() {
  if (process.env.NDK_HOME && existsSync(process.env.NDK_HOME)) return process.env.NDK_HOME
  const root = join(androidHome, 'ndk')
  const versions = existsSync(root) ? readdirSync(root).sort((a, b) => a.localeCompare(b, undefined, { numeric: true })) : []
  return versions.length ? join(root, versions[versions.length - 1]) : fail(`no NDK under ${root}`)
}
const ndk = findNdk()
const hostTag = { win32: 'windows-x86_64', linux: 'linux-x86_64', darwin: 'darwin-x86_64' }[process.platform]
const toolBin = join(ndk, 'toolchains', 'llvm', 'prebuilt', hostTag, 'bin')
if (!existsSync(toolBin)) fail(`NDK toolchain not found at ${toolBin}`)

// ------------------------------------------------------------------ frontend

if (!checkOnly && !flag('--no-frontend')) {
  run(process.execPath, [join(appDir, 'node_modules', 'vue-tsc', 'bin', 'vue-tsc.js'), '--noEmit'], { cwd: appDir })
  run(process.execPath, [join(appDir, 'node_modules', 'vite', 'bin', 'vite.js'), 'build'], { cwd: appDir })
}

// ------------------------------------------------------------------ rust

const javaDir = join(androidDir, 'app', 'src', 'main', 'java', ...identifier.split('.'))
mkdirSync(join(javaDir, 'generated'), { recursive: true })

for (const name of names) {
  const target = TARGETS[name]
  const envKey = target.triple.toUpperCase().replaceAll('-', '_')
  const tool = (suffix) => join(toolBin, `${target.clang}${minSdk}-${suffix}${isWindows ? '.cmd' : ''}`)
  const env = {
    ...process.env,
    // What the Tauri CLI sets for wry / tauri-build / tauri-codegen:
    WRY_ANDROID_PACKAGE: identifier,
    WRY_ANDROID_LIBRARY: libName,
    WRY_ANDROID_KOTLIN_FILES_OUT_DIR: join(javaDir, 'generated'),
    TAURI_ANDROID_PACKAGE_UNESCAPED: identifier,
    TAURI_ANDROID_PROJECT_PATH: androidDir,
    TAURI_ENV_TARGET_TRIPLE: target.triple,
    TAURI_ENV_PLATFORM: 'android',
    TAURI_ENV_FAMILY: 'unix',
    TAURI_ENV_ARCH: name === 'armv7' ? 'arm' : name,
    ...(release ? {} : { TAURI_ENV_DEBUG: 'true' }),
    // Full debug info makes each debug library ~300 MiB, and it all ends up in the APK.
    CARGO_PROFILE_DEV_DEBUG: process.env.CARGO_PROFILE_DEV_DEBUG ?? '0',
    // NDK toolchain (same choices as cargo-mobile2):
    ANDROID_NATIVE_API_LEVEL: String(minSdk),
    TARGET_CC: tool('clang'),
    TARGET_CXX: tool('clang++'),
    TARGET_AR: join(toolBin, `llvm-ar${isWindows ? '.exe' : ''}`),
    [`CARGO_TARGET_${envKey}_LINKER`]: tool('clang'),
    [`CARGO_TARGET_${envKey}_RUSTFLAGS`]: '-Clink-arg=-landroid -Clink-arg=-llog -Clink-arg=-lOpenSLES',
  }
  const cargoArgs = [checkOnly ? 'check' : 'build', '--lib', '--target', target.triple, '--features', 'tauri/custom-protocol']
  if (release) cargoArgs.push('--release')
  run('cargo', cargoArgs, { cwd: tauriDir, env })
  if (checkOnly) {
    run('cargo', ['check', '-p', 'freedrop-ime-android', '--lib', '--target', target.triple], {
      cwd: repoDir,
      env: { ...env, [`CARGO_TARGET_${envKey}_RUSTFLAGS`]: '-Clink-arg=-llog' },
    })
    continue
  }

  const built = join(tauriDir, 'target', target.triple, profile, `lib${libName}.so`)
  if (!existsSync(built)) fail(`${built} was not produced`)
  const jniDir = join(androidDir, 'app', 'src', 'main', 'jniLibs', target.abi)
  mkdirSync(jniDir, { recursive: true })
  const dest = join(jniDir, `lib${libName}.so`)
  // A symlink left by the Tauri CLI would make the copy write the file onto itself.
  if (lstatSync(dest, { throwIfNoEntry: false })) rmSync(dest, { force: true })
  copyFileSync(built, dest)
  console.log(`copied ${built} -> ${dest} (${(statSync(dest).size / 1048576).toFixed(1)} MiB)`)

  // The keyboard library lives in the root workspace.
  const imeEnv = { ...env, [`CARGO_TARGET_${envKey}_RUSTFLAGS`]: '-Clink-arg=-llog' }
  if (release) {
    imeEnv.CARGO_PROFILE_RELEASE_STRIP = 'none'
    imeEnv.CARGO_PROFILE_RELEASE_DEBUG = 'line-tables-only'
  }
  const imeArgs = ['build', '-p', 'freedrop-ime-android', '--lib', '--target', target.triple]
  if (release) imeArgs.push('--release')
  run('cargo', imeArgs, { cwd: repoDir, env: imeEnv })
  const imeBuilt = join(repoDir, 'target', target.triple, profile, 'libfreedrop_ime.so')
  if (!existsSync(imeBuilt)) fail(`${imeBuilt} was not produced`)
  const imeDest = join(jniDir, 'libfreedrop_ime.so')
  if (lstatSync(imeDest, { throwIfNoEntry: false })) rmSync(imeDest, { force: true })
  if (release) {
    const symDir = join(repoDir, 'target', 'android-symbols', target.abi)
    mkdirSync(symDir, { recursive: true })
    copyFileSync(imeBuilt, join(symDir, 'libfreedrop_ime.so'))
    run(join(toolBin, `llvm-strip${isWindows ? '.exe' : ''}`), ['--strip-debug', '-o', imeDest, imeBuilt])
  } else {
    copyFileSync(imeBuilt, imeDest)
  }
  console.log(`copied ${imeBuilt} -> ${imeDest} (${(statSync(imeDest).size / 1048576).toFixed(1)} MiB)`)
}

if (checkOnly || flag('--no-gradle')) process.exit(0)

// ------------------------------------------------------------------ keyboard dictionary

if (!flag('--no-dict')) await buildDictionary()

async function buildDictionary() {
  const imeDir = join(repoDir, 'crates', 'freedrop-ime')
  const sourcePath = join(imeDir, 'dict', 'source.json')
  const source = JSON.parse(readFileSync(sourcePath, 'utf8'))
  const cacheDir = join(repoDir, 'target', 'rime-ice', source.commit)
  const sha256 = (data) => createHash('sha256').update(data).digest('hex')
  const files = {}
  for (const { path, sha256: want } of source.files) {
    const local = join(cacheDir, ...path.split('/'))
    if (!existsSync(local) || sha256(readFileSync(local)) !== want) {
      const url = `https://raw.githubusercontent.com/iDvel/rime-ice/${source.commit}/${path}`
      console.log(`downloading ${url}`)
      const response = await fetch(url)
      if (!response.ok) fail(`${url}: HTTP ${response.status}`)
      const data = Buffer.from(await response.arrayBuffer())
      if (sha256(data) !== want) fail(`${path}: SHA-256 does not match dict/source.json`)
      mkdirSync(dirname(local), { recursive: true })
      writeFileSync(local, data)
    }
    files[path.split('/').pop().replace('.dict.yaml', '')] = local
  }
  // The tiers' layers (docs/IME-DESIGN.md, section 3); each holds what it adds to the ones before.
  const layers = [
    ['base.lex', ['8105', 'base']],
    ['ext.lex', ['ext', 'others']],
    ['tencent.lex', ['tencent']],
  ]
  const outDir = join(androidDir, 'app', 'src', 'main', 'assets', 'ime')
  // The single-file dictionary of earlier builds.
  rmSync(join(outDir, 'pinyin.lex'), { force: true })
  // Rebuild when the pinned files or the compiler changed.
  const newest = Math.max(
    statSync(sourcePath).mtimeMs,
    ...readdirSync(join(imeDir, 'src'), { recursive: true }).map((f) => statSync(join(imeDir, 'src', f)).mtimeMs),
  )
  const outs = layers.map(([name]) => join(outDir, name))
  if (outs.every((o) => existsSync(o) && statSync(o).mtimeMs > newest)) {
    console.log(`dictionary up to date: ${outDir}`)
    return
  }
  mkdirSync(outDir, { recursive: true })
  const dictcArgs = layers.flatMap(([name, sources]) => [
    '--layer',
    join(outDir, name),
    ...sources.map((s) => files[s] ?? fail(`dict/source.json has no ${s}.dict.yaml`)),
  ])
  run('cargo', ['run', '--release', '-p', 'freedrop-ime', '--bin', 'freedrop-dictc', '--', ...dictcArgs], { cwd: repoDir })
}

// ------------------------------------------------------------------ version

// versionCode = major*1000000 + minor*1000 + patch*10 + n, where n = N for "-pre.N" (1..8) and 9
// for a release, so a prerelease sorts below its release and everything sorts above 1.1.0
// (1001000, the last version under the old rule). Same rule: src-tauri/src/update/verify.rs and
// .github/workflows/release.yml. Written on every build, so no worktree needs a hand-copied file.
function versionCode(version) {
  const m = /^(\d+)\.(\d+)\.(\d+)(?:-pre\.([1-8]))?$/.exec(version)
  if (!m) return null
  const [major, minor, patch] = [Number(m[1]), Number(m[2]), Number(m[3])]
  if (minor > 999 || patch > 99) return null
  return major * 1_000_000 + minor * 1_000 + patch * 10 + (m[4] ? Number(m[4]) : 9)
}

if (!checkOnly && !flag('--no-gradle')) {
  const version = config.version
  const code = versionCode(version) ?? fail(`version "${version}" does not fit X.Y.Z or X.Y.Z-pre.N (N = 1..8)`)
  writeFileSync(
    join(androidDir, 'app', 'tauri.properties'),
    `tauri.android.versionName=${version}\ntauri.android.versionCode=${code}\n`,
  )
  console.log(`\nversion ${version}, versionCode ${code}`)
}

// ------------------------------------------------------------------ gradle

const all = names.length === Object.keys(TARGETS).length
const single = names.length === 1 ? TARGETS[names[0]] : null
const flavor = single ? single.arch.replace(/^./, (c) => c.toUpperCase()) : 'Universal'
const gradleArgs = [`assemble${flavor}${release ? 'Release' : 'Debug'}`, '-PfreedropPrebuiltRust=true']
if (!single && !all) {
  gradleArgs.push(
    `-PabiList=${names.map((n) => TARGETS[n].abi).join(',')}`,
    `-ParchList=${names.map((n) => TARGETS[n].arch).join(',')}`,
    `-PtargetList=${names.join(',')}`,
  )
}
run(join(androidDir, isWindows ? 'gradlew.bat' : 'gradlew'), gradleArgs, { cwd: androidDir })

const apkDir = join(androidDir, 'app', 'build', 'outputs', 'apk', flavor.toLowerCase(), profile)
if (existsSync(apkDir)) {
  for (const file of readdirSync(apkDir).filter((f) => f.endsWith('.apk'))) {
    const path = join(apkDir, file)
    console.log(`\nAPK: ${path} (${(statSync(path).size / 1048576).toFixed(1)} MiB)`)
  }
}
