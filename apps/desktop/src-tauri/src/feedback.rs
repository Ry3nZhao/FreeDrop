//! "Report a problem" (docs/UPDATER-DESIGN.md, section 10): opens GitHub's new-issue page with
//! the bug form (.github/ISSUE_TEMPLATE/bug_report.yml) partly filled in: version, system and a
//! diagnostic summary. The user writes the rest and submits it on GitHub; FreeDrop sends nothing.
//!
//! The summary only holds the app's own state and is redacted here, before the user sees it:
//! addresses, paths, device names, long hex strings (ids, fingerprints) and quoted text (file
//! names, clipboard previews) become placeholders. Never included: keys, pairing codes,
//! clipboard or file contents.

use std::sync::LazyLock;

use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use regex::Regex;
use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::state::AppState;
use crate::update;

/// Keeps the page address well below what browsers and GitHub accept.
const MAX_LOGS: usize = 4000;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackDraft {
    /// The prefilled new-issue page.
    pub url: String,
    pub version: String,
    pub system: String,
    pub logs: String,
}

pub async fn draft(app: &AppHandle) -> FeedbackDraft {
    let status = update::status(app);
    let version = format!(
        "{} ({} channel, {})",
        status.current_version(),
        status.channel_name(),
        serde_json::to_value(update::install_kind())
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default(),
    );
    let app2 = app.clone();
    let (system, extra_log) =
        tauri::async_runtime::spawn_blocking(move || (system_line(), recent_log(&app2)))
            .await
            .unwrap_or_default();
    let mut logs = diagnostics(app, &status);
    if !extra_log.trim().is_empty() {
        logs.push_str("\n\n");
        logs.push_str(extra_log.trim());
    }
    let logs = truncate(&redact(&logs, &known_names(app)), MAX_LOGS);
    let url = issue_url(&version, &system, &logs);
    FeedbackDraft {
        url,
        version,
        system,
        logs,
    }
}

fn issue_url(version: &str, system: &str, logs: &str) -> String {
    const QUERY: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~');
    let enc = |s: &str| utf8_percent_encode(s, QUERY).to_string();
    format!(
        "https://github.com/{}/issues/new?template=bug_report.yml&version={}&devices={}&logs={}",
        update::verify::REPO,
        enc(version),
        enc(system),
        enc(logs)
    )
}

/// Device and system names the summary must not contain.
fn known_names(app: &AppHandle) -> Vec<String> {
    let node = &app.state::<AppState>().node;
    let mut names: Vec<String> = std::iter::once(node.get_self().name)
        .chain(node.list_devices().into_iter().map(|d| d.name))
        .chain(node.list_my_devices().into_iter().map(|d| d.name))
        .chain(node.list_transfers().into_iter().map(|t| t.peer_name))
        .filter(|n| n.chars().count() >= 2)
        .collect();
    // Longest first, so that "Ryen's PC 2" is not left as "<device> 2".
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    names.dedup();
    names
}

fn diagnostics(app: &AppHandle, status: &update::UpdateStatus) -> String {
    let state = app.state::<AppState>();
    let node = &state.node;
    let vis = node.get_visibility();
    let online = node.list_devices().iter().filter(|d| d.online).count();
    let paired = node.list_my_devices().len();
    let clip = node.clipboard_status();
    let mut out = format!(
        "visibility: {:?}\ndevices: {online} online, {paired} paired\nclipboard: {:?}, enabled {}, backend {}",
        vis.mode,
        clip.state,
        clip.enabled,
        clip.backend.as_deref().unwrap_or("-"),
    );
    if let Some(reason) = clip.reason {
        out.push_str(&format!(" ({reason})"));
    }
    out.push_str(&format!(
        "\nbluetooth discovery: {} (supported: {})",
        crate::ble::mode(),
        crate::ble::supported()
    ));
    let last = if status.last_check_ms() == 0 {
        "never".to_string()
    } else {
        format!(
            "{} min ago",
            update::now_ms().saturating_sub(status.last_check_ms()) / 60_000
        )
    };
    out.push_str(&format!("\nupdate check: {last}"));
    if let Some(e) = status.error_text() {
        out.push_str(&format!(", error: {e}"));
    }
    out
}

#[cfg(desktop)]
fn recent_log(app: &AppHandle) -> String {
    // The desktop app keeps no log except the reasons start-up failed.
    let Ok(dir) = app.path().app_log_dir() else {
        return String::new();
    };
    let Ok(text) = std::fs::read_to_string(dir.join("startup-error.log")) else {
        return String::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    let tail = &lines[lines.len().saturating_sub(5)..];
    format!("startup errors (last {}):\n{}", tail.len(), tail.join("\n"))
}

/// Android: this process's recent warnings and errors from logcat (Kotlin, `diag.log`).
#[cfg(target_os = "android")]
fn recent_log(_app: &AppHandle) -> String {
    crate::android::call("diag.log", "")
        .map(|l| format!("recent warnings:\n{l}"))
        .unwrap_or_default()
}

/// iOS: no log is kept.
#[cfg(target_os = "ios")]
fn recent_log(_app: &AppHandle) -> String {
    String::new()
}

#[cfg(target_os = "ios")]
fn system_line() -> String {
    format!("iOS, {}", std::env::consts::ARCH)
}

#[cfg(target_os = "android")]
fn system_line() -> String {
    crate::android::call("diag.device", "").unwrap_or_else(|_| "Android".into())
}

#[cfg(desktop)]
fn system_line() -> String {
    let info = os_info::get();
    let mut line = format!("{} {}", info.os_type(), info.version());
    if let Some(edition) = info.edition() {
        line.push_str(&format!(" ({edition})"));
    }
    line.push_str(&format!(", {}", std::env::consts::ARCH));
    #[cfg(target_os = "linux")]
    {
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
        if !desktop.is_empty() || !session.is_empty() {
            line.push_str(&format!(", {desktop} {session}").trim_end().to_string());
        }
    }
    line
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…", &text[..end])
}

static PATTERNS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        // quoted text: file names, clipboard previews, messages
        (r#""[^"\n]*"|'[^'\n]*'|“[^”\n]*”"#, "<text>"),
        (r"[\w.+-]+@[\w-]+(\.[\w-]+)+", "<email>"),
        (r"(?i)\b([0-9a-f]{2}[:-]){5}[0-9a-f]{2}\b", "<mac>"),
        // IPv6 (with ::, scope ids) before IPv4 and hex
        // (compressed "fe80::1%12" and the full form; not "12:30:45" or "std::fs")
        (
            r"(?i)\b(?:[0-9a-f]{1,4}:)*[0-9a-f]{0,4}::(?:[0-9a-f]{1,4}:)*[0-9a-f]{1,4}\b(?:%\w+)?",
            "<ip>",
        ),
        (
            r"(?i)\b(?:[0-9a-f]{1,4}:){4,7}[0-9a-f]{1,4}\b(?:%\w+)?",
            "<ip>",
        ),
        (r"\b(?:\d{1,3}\.){3}\d{1,3}(?::\d+)?\b", "<ip>"),
        // Windows and Unix paths, content URIs
        (r"(?i)\b[a-z]:\\[^\s,;)]*", "<path>"),
        (r"\bcontent://[^\s,;)]*", "<uri>"),
        (r"(?:~|\B)/[^\s,;)]*/[^\s,;)]*", "<path>"),
        // device ids, key fingerprints, tokens
        (r"(?i)\b[0-9a-f]{16,}\b", "<hex>"),
        (r"\b[A-Za-z0-9+/_-]{32,}={0,2}", "<token>"),
    ]
    .into_iter()
    .map(|(re, with)| (Regex::new(re).expect("valid pattern"), with))
    .collect()
});

/// Replaces what could identify the user, their devices or their files.
pub fn redact(text: &str, names: &[String]) -> String {
    let mut out = text.to_owned();
    for name in names {
        out = out.replace(name.as_str(), "<device>");
    }
    for (re, with) in PATTERNS.iter() {
        out = re.replace_all(&out, *with).into_owned();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_identifying_text() {
        let names = vec!["Ryen's Laptop".to_string(), "Pixel".to_string()];
        let text = "sent \"holiday photo.jpg\" to Ryen's Laptop at 192.168.1.20:53317 via fe80::1c2a:3bff:fe4d:5e6f%12\n\
                    peer Pixel id 9f86d081884c7d659a2feaa0c55ad015 mac aa:bb:cc:dd:ee:ff\n\
                    saved to C:\\Users\\Ryen\\Downloads\\x.zip and /home/ryen/Downloads/y.txt, mail me@example.com\n\
                    uri content://media/external/images/1 token dGhpc2lzYXZlcnlsb25nYmFzZTY0dG9rZW52YWx1ZQ==";
        let out = redact(text, &names);
        for leak in [
            "holiday",
            "Ryen",
            "192.168",
            "fe80",
            "Pixel",
            "9f86d0",
            "aa:bb",
            "Downloads",
            "example.com",
            "media/external",
            "dGhpc2l",
        ] {
            assert!(!out.contains(leak), "{leak} left in: {out}");
        }
        assert!(
            out.contains("<device>") && out.contains("<ip>") && out.contains("<path>"),
            "{out}"
        );
        // Ordinary words, versions and counts stay readable.
        let plain = "clipboard: Running, enabled true, backend wl-clipboard (version 2.2.1), 3 online at 12:30:45 in freedrop_net::mdns";
        assert_eq!(redact(plain, &[]), plain);
    }

    #[test]
    fn url_encodes_and_truncates() {
        let url = issue_url("1.2.0 (stable channel, nsis)", "Windows 11", "a&b=c\nd");
        assert!(url.starts_with("https://github.com/Ry3nZhao/FreeDrop/issues/new?template=bug_report.yml&version=1.2.0%20%28stable"));
        assert!(url.ends_with("&logs=a%26b%3Dc%0Ad"));
        assert_eq!(truncate("中文中文", 4), "中\n…");
    }
}
