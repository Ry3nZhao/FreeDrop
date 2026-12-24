//! The trust part of updates (docs/UPDATER-DESIGN.md, 2.4 and 3.1), without any I/O:
//!
//!   - minisign signatures made with the updater key (`tauri signer sign`), whose public key is
//!     `plugins.updater.pubkey` in tauri.conf.json (both base64 text, as Tauri writes them);
//!   - the signed manifests `latest.json` (desktop) and `latest-android.json`, each with a `.sig`
//!     whose trusted comment names the file and the version;
//!   - which GitHub release a channel points at, and which APK fits a device.
//!
//! Every download URL must point into this repository's releases.

use std::cmp::Ordering;

use base64::Engine;
use minisign_verify::{PublicKey, Signature};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const REPO: &str = "Ry3nZhao/FreeDrop";
#[cfg_attr(target_os = "android", allow(dead_code))]
pub const DESKTOP_MANIFEST: &str = "latest.json";
#[cfg_attr(desktop, allow(dead_code))]
pub const ANDROID_MANIFEST: &str = "latest-android.json";

/// Release downloads all live below this prefix.
pub fn download_prefix() -> String {
    format!("https://github.com/{REPO}/releases/download/")
}

/// Stable channel: GitHub's "latest release" never points at a prerelease or a draft.
pub fn stable_url(file: &str) -> String {
    format!("https://github.com/{REPO}/releases/latest/download/{file}")
}

/// Beta channel: the recent releases, prereleases included (see [`pick_release`]).
pub fn releases_api_url() -> String {
    format!("https://api.github.com/repos/{REPO}/releases?per_page=20")
}

pub fn release_page(version: &str) -> String {
    format!("https://github.com/{REPO}/releases/tag/v{version}")
}

pub fn parse_version(text: &str) -> Option<Version> {
    Version::parse(text.trim().trim_start_matches('v')).ok()
}

fn base64_text(text: &str) -> Result<String, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .map_err(|_| "not base64".to_string())?;
    String::from_utf8(bytes).map_err(|_| "not text".to_string())
}

/// Checks `data` against a Tauri signature (`.sig` content) and returns the signed trusted
/// comment, e.g. `timestamp:1796414462\tfile:latest.json\tversion:1.2.0`.
pub fn verify_signature(data: &[u8], signature: &str, pubkey: &str) -> Result<String, String> {
    let key = PublicKey::decode(&base64_text(pubkey).map_err(|e| format!("public key: {e}"))?)
        .map_err(|e| format!("public key: {e}"))?;
    let sig = Signature::decode(&base64_text(signature).map_err(|e| format!("signature: {e}"))?)
        .map_err(|e| format!("signature: {e}"))?;
    key.verify(data, &sig, true)
        .map_err(|e| format!("signature does not match: {e}"))?;
    // Only now is the trusted comment trustworthy: the global signature covers it.
    Ok(sig.trusted_comment().to_owned())
}

/// A `key:value` field of a trusted comment (`file`, `version`, `timestamp`).
pub fn signed_field<'a>(comment: &'a str, key: &str) -> Option<&'a str> {
    comment.split('\t').find_map(|field| {
        field
            .strip_prefix(key)
            .and_then(|rest| rest.strip_prefix(':'))
    })
}

/// Verifies a signed file: signature, the file name it was signed as, and (when the signature
/// carries one) the version it was signed for.
pub fn verify_signed_file(
    data: &[u8],
    signature: &str,
    pubkey: &str,
    file_name: &str,
    version: Option<&Version>,
) -> Result<(), String> {
    let comment = verify_signature(data, signature, pubkey)?;
    match signed_field(&comment, "file") {
        Some(signed) if signed == file_name => {}
        Some(signed) => return Err(format!("signed as {signed}, not {file_name}")),
        None => return Err("the signature names no file".into()),
    }
    if let Some(expected) = version {
        let signed = signed_field(&comment, "version").ok_or("the signature names no version")?;
        if parse_version(signed).as_ref() != Some(expected) {
            return Err(format!("signed for version {signed}, not {expected}"));
        }
    }
    Ok(())
}

/// A verified update manifest: the signature matched, it was signed as `file` and for the
/// version it announces.
pub struct Manifest {
    pub version: Version,
    pub notes: Option<String>,
    pub pub_date: Option<String>,
    pub json: Value,
}

pub fn open_manifest(
    bytes: &[u8],
    signature: &str,
    pubkey: &str,
    file: &str,
) -> Result<Manifest, String> {
    // The version inside is only read once the signature checked out.
    verify_signature(bytes, signature, pubkey)?;
    let json: Value = serde_json::from_slice(bytes).map_err(|e| format!("manifest: {e}"))?;
    let version = json
        .get("version")
        .and_then(Value::as_str)
        .and_then(parse_version)
        .ok_or("manifest: no valid version")?;
    verify_signed_file(bytes, signature, pubkey, file, Some(&version))?;
    Ok(Manifest {
        version,
        notes: json.get("notes").and_then(Value::as_str).map(str::to_owned),
        pub_date: json
            .get("pub_date")
            .and_then(Value::as_str)
            .map(str::to_owned),
        json,
    })
}

/// Where a channel's manifest and its signature are.
#[derive(Debug, Clone, PartialEq)]
pub struct Located {
    pub manifest_url: String,
    pub signature_url: String,
}

/// Beta channel: of the releases GitHub lists (`/repos/{REPO}/releases`), the one with the
/// highest version that carries `file`, prereleases and releases alike, drafts never. The listing
/// is not signed; it only says where to look, and the manifest found there is verified.
pub fn pick_release(releases: &Value, file: &str) -> Option<Located> {
    let sig_name = format!("{file}.sig");
    let prefix = download_prefix();
    let mut best: Option<(Version, Located)> = None;
    for release in releases.as_array()? {
        if release
            .get("draft")
            .and_then(Value::as_bool)
            .unwrap_or(true)
        {
            continue;
        }
        let Some(version) = release
            .get("tag_name")
            .and_then(Value::as_str)
            .and_then(parse_version)
        else {
            continue;
        };
        let assets = release.get("assets").and_then(Value::as_array);
        let url_of = |name: &str| {
            assets?
                .iter()
                .find(|a| a.get("name").and_then(Value::as_str) == Some(name))?
                .get("browser_download_url")?
                .as_str()
                .filter(|url| url.starts_with(&prefix))
                .map(str::to_owned)
        };
        let (Some(manifest_url), Some(signature_url)) = (url_of(file), url_of(&sig_name)) else {
            continue;
        };
        if best
            .as_ref()
            .is_none_or(|(v, _)| version.cmp(v) == Ordering::Greater)
        {
            best = Some((
                version,
                Located {
                    manifest_url,
                    signature_url,
                },
            ));
        }
    }
    best.map(|(_, located)| located)
}

// ---------------------------------------------------------------------------- Android
// (Also built on desktop, for the tests.)

/// `latest-android.json` (docs/UPDATER-DESIGN.md 3.1).
#[cfg_attr(desktop, allow(dead_code))]
#[derive(Debug, Deserialize)]
pub struct AndroidManifest {
    pub version: String,
    pub version_code: i64,
    #[serde(default)]
    pub min_sdk: i64,
    pub apks: Vec<Apk>,
}

#[cfg_attr(desktop, allow(dead_code))]
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Apk {
    /// `arm64-v8a`, or `universal` for the package with all four ABIs.
    pub abi: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
    /// The updater key's signature of the APK (`.sig` content).
    pub signature: String,
}

#[cfg_attr(desktop, allow(dead_code))]
impl Apk {
    /// The file name the APK was signed as (the last part of its URL).
    pub fn file_name(&self) -> &str {
        self.url.rsplit('/').next().unwrap_or_default()
    }
}

/// The ABI's own package when there is one (smaller), otherwise the universal one. Only packages
/// from this repository's releases are considered.
#[cfg_attr(desktop, allow(dead_code))]
pub fn choose_apk<'a>(apks: &'a [Apk], primary_abi: &str) -> Option<&'a Apk> {
    let prefix = download_prefix();
    let usable = |a: &&Apk| a.url.starts_with(&prefix) && !a.file_name().is_empty();
    apks.iter()
        .filter(usable)
        .find(|a| a.abi == primary_abi)
        .or_else(|| apks.iter().filter(usable).find(|a| a.abi == "universal"))
}

/// A downloaded APK: size, SHA-256 from the signed manifest, then the updater key's signature
/// bound to the file name and version.
#[cfg_attr(desktop, allow(dead_code))]
pub fn verify_apk(bytes: &[u8], apk: &Apk, version: &Version, pubkey: &str) -> Result<(), String> {
    if bytes.len() as u64 != apk.size {
        return Err(format!("size {} instead of {}", bytes.len(), apk.size));
    }
    let digest = Sha256::digest(bytes);
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    if !hex.eq_ignore_ascii_case(apk.sha256.trim()) {
        return Err("SHA-256 does not match the manifest".into());
    }
    verify_signed_file(
        bytes,
        &apk.signature,
        pubkey,
        apk.file_name(),
        Some(version),
    )
}

/// Android versionCode for a version (docs/UPDATER-DESIGN.md, section 5):
/// `major*1_000_000 + minor*1_000 + patch*10 + n`, n = N for `-pre.N` (1..=8), 9 for a release.
/// The same rule is in scripts/android-build.mjs and the release workflow.
#[cfg_attr(not(test), allow(dead_code))]
pub fn version_code(version: &Version) -> Option<i64> {
    let n = if version.pre.is_empty() {
        9
    } else {
        let n: i64 = version.pre.as_str().strip_prefix("pre.")?.parse().ok()?;
        if !(1..=8).contains(&n) {
            return None;
        }
        n
    };
    if version.minor > 999 || version.patch > 99 {
        return None;
    }
    Some(
        version.major as i64 * 1_000_000
            + version.minor as i64 * 1_000
            + version.patch as i64 * 10
            + n,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // A throwaway key made with `tauri signer generate` for these tests only (no password). It
    // signs nothing else; the real public key is in tauri.conf.json.
    const PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDhGQThEQ0Q1M0EzQkVCOTQKUldTVTZ6czYxZHlvajJwTHR2ZDJRTlJZRDR5bmVxUDM4cVF5Wm1DMkhibHBEM1REclFUTWpGV1EK";
    // `tauri signer sign latest.json` over `{"version":"1.2.0"}` (no version in the comment).
    const MANIFEST: &[u8] = br#"{"version":"1.2.0"}"#;
    const MANIFEST_SIG: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVTVTZ6czYxZHlvajgvZkt0ZnlNU1BFb3hyMGNTU21CNW9HeDZyK29nNGRzZWl6OGJaNFQzV01mRU5MN2NCM0hZSkRZdVJWdHQ0ck1VeTllS0hJdzByeWk1WlVKZC9GYUFBPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk2NDE0NDU2CWZpbGU6bGF0ZXN0Lmpzb24KeDV3cTczbittaVowbzJYTm1XMjdMS2l3aTlKcDNvdTNYVXVVeTRPdm8zOHpsa3lXOWp3cEZpTXIyRzZMM2JpaFFxRGZYMVRsa25vRDNuNVcvaWZLQ1E9PQo=";
    // `tauri signer sign --app-version 1.2.0 FreeDrop_1.2.0_android-arm64.apk` over `apk-bytes`.
    const APK: &[u8] = b"apk-bytes";
    const APK_SIG: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVTVTZ6czYxZHlvajJXeXBOOHVyeDhTZVBSN0ZpSCtscWtHSUJyMkVzclFiZko4YTZYNTNaNVRwRDBzakYyaGZSeWR5SlBiekhnaUtyQmJROWFnSjQwZVlXSzNmcUZFN2dZPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk2NDE0NDYyCWZpbGU6RnJlZURyb3BfMS4yLjBfYW5kcm9pZC1hcm02NC5hcGsJdmVyc2lvbjoxLjIuMApRVkpUdGVjQVg3VzBDNTRmS1ovWlc1UytSZWNPZk9rcytBdU4yRUl3QmMwaXJySC84a3QxL1RQWEh4MjJQSnpuVnNwWDJDenJKYzZEd21YaCthb0FDZz09Cg==";

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn signature_and_trusted_comment() {
        let comment = verify_signature(APK, APK_SIG, PUBKEY).unwrap();
        assert_eq!(
            signed_field(&comment, "file"),
            Some("FreeDrop_1.2.0_android-arm64.apk")
        );
        assert_eq!(signed_field(&comment, "version"), Some("1.2.0"));
        assert!(verify_signature(b"apk-bytez", APK_SIG, PUBKEY).is_err());
        assert!(verify_signature(APK, MANIFEST_SIG, PUBKEY).is_err());
    }

    #[test]
    fn manifest_needs_its_name_and_version_signed() {
        // This fixture was signed without --app-version: refused, the release workflow always passes it.
        let err = open_manifest(MANIFEST, MANIFEST_SIG, PUBKEY, DESKTOP_MANIFEST)
            .err()
            .unwrap();
        assert!(err.contains("no version"), "{err}");
        // Signed as latest.json, presented as the Android manifest.
        assert!(
            verify_signed_file(MANIFEST, MANIFEST_SIG, PUBKEY, ANDROID_MANIFEST, None).is_err()
        );
        assert!(verify_signed_file(MANIFEST, MANIFEST_SIG, PUBKEY, DESKTOP_MANIFEST, None).is_ok());
    }

    #[test]
    fn apk_checks() {
        let apk = Apk {
            abi: "arm64-v8a".into(),
            url: format!(
                "{}v1.2.0/FreeDrop_1.2.0_android-arm64.apk",
                download_prefix()
            ),
            size: APK.len() as u64,
            sha256: "c5d0f0d1f3d4c0b0bd0e3a4a9b5ccce7a1fc9d71f0d6f23aa8e3d4f7c5e70f5e".into(),
            signature: APK_SIG.into(),
        };
        let real = Sha256::digest(APK)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        assert!(verify_apk(APK, &apk, &v("1.2.0"), PUBKEY)
            .unwrap_err()
            .contains("SHA-256"));
        let apk = Apk {
            sha256: real,
            ..apk
        };
        verify_apk(APK, &apk, &v("1.2.0"), PUBKEY).unwrap();
        // Signed for 1.2.0, announced as 1.3.0: an old package passed off as new.
        assert!(verify_apk(APK, &apk, &v("1.3.0"), PUBKEY)
            .unwrap_err()
            .contains("version"));
        let renamed = Apk {
            url: format!("{}v1.2.0/other.apk", download_prefix()),
            ..apk.clone()
        };
        assert!(verify_apk(APK, &renamed, &v("1.2.0"), PUBKEY)
            .unwrap_err()
            .contains("signed as"));
        let short = Apk { size: 3, ..apk };
        assert!(verify_apk(APK, &short, &v("1.2.0"), PUBKEY).is_err());
    }

    #[test]
    fn apk_choice() {
        let apk = |abi: &str, url: &str| Apk {
            abi: abi.into(),
            url: url.into(),
            size: 1,
            sha256: String::new(),
            signature: String::new(),
        };
        let p = download_prefix();
        let both = vec![
            apk("universal", &format!("{p}v1/u.apk")),
            apk("arm64-v8a", &format!("{p}v1/a.apk")),
        ];
        assert_eq!(choose_apk(&both, "arm64-v8a").unwrap().abi, "arm64-v8a");
        assert_eq!(choose_apk(&both, "x86_64").unwrap().abi, "universal");
        let foreign = vec![apk("arm64-v8a", "https://example.com/a.apk")];
        assert!(choose_apk(&foreign, "arm64-v8a").is_none());
    }

    #[test]
    fn beta_channel_picks_the_highest_release() {
        let p = download_prefix();
        let rel = |tag: &str, draft: bool, files: &[&str]| {
            json!({
                "tag_name": tag,
                "draft": draft,
                "prerelease": tag.contains("pre"),
                "assets": files.iter().map(|f| json!({"name": f, "browser_download_url": format!("{p}{tag}/{f}")})).collect::<Vec<_>>(),
            })
        };
        let full = [DESKTOP_MANIFEST, "latest.json.sig"];
        let list = json!([
            rel("v1.3.0-pre.1", true, &full),
            rel("v1.2.0", false, &full),
            rel("v1.2.1-pre.2", false, &full),
            rel("v1.2.1-pre.3", false, &[DESKTOP_MANIFEST]),
            rel("v1.1.0", false, &[]),
        ]);
        let got = pick_release(&list, DESKTOP_MANIFEST).unwrap();
        assert_eq!(got.manifest_url, format!("{p}v1.2.1-pre.2/latest.json"));
        assert_eq!(
            got.signature_url,
            format!("{p}v1.2.1-pre.2/latest.json.sig")
        );
        // A final release outranks its prereleases.
        let list = json!([
            rel("v1.2.1-pre.2", false, &full),
            rel("v1.2.1", false, &full)
        ]);
        assert_eq!(
            pick_release(&list, DESKTOP_MANIFEST).unwrap().manifest_url,
            format!("{p}v1.2.1/latest.json")
        );
        // Assets hosted elsewhere are ignored.
        let odd = json!([{ "tag_name": "v9.0.0", "draft": false, "assets": [
            {"name": "latest.json", "browser_download_url": "https://example.com/latest.json"},
            {"name": "latest.json.sig", "browser_download_url": "https://example.com/latest.json.sig"}]}]);
        assert!(pick_release(&odd, DESKTOP_MANIFEST).is_none());
    }

    #[test]
    fn version_codes() {
        assert_eq!(version_code(&v("1.2.0-pre.1")), Some(1_002_001));
        assert_eq!(version_code(&v("1.2.0")), Some(1_002_009));
        assert_eq!(version_code(&v("1.2.1")), Some(1_002_019));
        // Above everything already published (1.1.0 was 1001000).
        assert!(version_code(&v("1.1.1-pre.1")).unwrap() > 1_001_000);
        assert!(version_code(&v("1.2.0-pre.9")).is_none());
        assert!(version_code(&v("1.2.0-beta.1")).is_none());
        assert!(version_code(&v("1.2.100")).is_none());
        assert!(version_code(&v("1.2.0-pre.1")) < version_code(&v("1.2.0")));
    }
}
