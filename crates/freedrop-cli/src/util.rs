//! Shared helpers for the command line: device lookup and formatting.

use std::time::Duration;

use anyhow::{Result, bail};
use freedrop_core::{
    Device, Direction, ItemKind, Node, Transfer, TransferState, Trust, Visibility, VisibilityState,
    now_unix_ms,
};

/// Find the device a user means by an ID, an ID prefix or a name.
pub(crate) fn find_device(devices: &[Device], spec: &str) -> Result<Option<Device>> {
    let wanted = spec.trim().to_lowercase();
    if wanted.is_empty() {
        bail!("empty device name");
    }
    if let Some(exact) = devices
        .iter()
        .find(|device| device.id.to_string() == wanted)
    {
        return Ok(Some(exact.clone()));
    }
    let by_name: Vec<&Device> = devices
        .iter()
        .filter(|device| device.name.to_lowercase() == wanted)
        .collect();
    let by_prefix: Vec<&Device> = devices
        .iter()
        .filter(|device| wanted.len() >= 4 && device.id.to_string().starts_with(&wanted))
        .collect();
    let matches = if by_name.is_empty() {
        by_prefix
    } else {
        by_name
    };
    match matches.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some((*one).clone())),
        many => bail!(
            "{spec:?} is ambiguous: {}",
            many.iter()
                .map(|device| format!("{} ({})", device.name, short(&device.id.to_string())))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Wait until a device matching `spec` is online.
pub(crate) async fn wait_for_device(node: &Node, spec: &str, timeout: Duration) -> Result<Device> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let online: Vec<Device> = node
            .list_devices()
            .into_iter()
            .filter(|d| d.online)
            .collect();
        if let Some(device) = find_device(&online, spec)? {
            return Ok(device);
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "no device matching {spec:?} was found within {} s (is it visible to this device?)",
                timeout.as_secs()
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

pub(crate) fn short(id: &str) -> &str {
    &id[..id.len().min(8)]
}

pub(crate) fn trust_label(trust: Trust) -> &'static str {
    match trust {
        Trust::Mine => "mine",
        Trust::Known => "known",
        Trust::Stranger => "stranger",
    }
}

pub(crate) fn print_devices(devices: &[Device]) {
    if devices.is_empty() {
        println!("(no devices)");
        return;
    }
    let width = devices
        .iter()
        .map(|device| device.name.chars().count())
        .max()
        .unwrap_or(4)
        .max(4);
    println!(
        "{:<32}  {:<width$}  {:<8}  {:<8}  STATUS",
        "ID", "NAME", "KIND", "TRUST"
    );
    for device in devices {
        println!(
            "{:<32}  {:<width$}  {:<8}  {:<8}  {}{}",
            device.id.to_string(),
            device.name,
            device.kind.as_str(),
            trust_label(device.trust),
            if device.online { "online" } else { "offline" },
            via(device),
        );
    }
}

/// `" via xiaomi (identity not checked)"` for another vendor's protocol.
fn via(device: &Device) -> String {
    if device.protocol == freedrop_core::external::ProtocolId::FreeDrop {
        return String::new();
    }
    let unchecked = device.auth.is_some_and(|auth| auth.warns());
    format!(
        " via {}{}",
        device.protocol.as_str(),
        if unchecked {
            " (identity not checked)"
        } else {
            ""
        }
    )
}

pub(crate) fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub(crate) fn describe_items(transfer: &Transfer) -> String {
    let mut parts: Vec<String> = transfer
        .items
        .iter()
        .take(3)
        .map(|item| match item.kind {
            ItemKind::File => format!("{} ({})", item.name, human_size(item.size)),
            ItemKind::Folder => format!(
                "{}/ ({} files, {})",
                item.name,
                item.file_count,
                human_size(item.size)
            ),
            ItemKind::Text => format!("text ({})", human_size(item.size)),
        })
        .collect();
    if transfer.items.len() > 3 {
        parts.push(format!("and {} more", transfer.items.len() - 3));
    }
    parts.join(", ")
}

pub(crate) fn print_transfer_line(transfer: &Transfer) {
    let id = transfer.id.to_string();
    let arrow = match transfer.direction {
        Direction::Send => "->",
        Direction::Receive => "<-",
    };
    let head = format!("[{}] {arrow} {}", short(&id), transfer.peer_name);
    match transfer.state {
        TransferState::Waiting => println!("{head}: waiting for an answer"),
        TransferState::Transferring => {
            let percent = if transfer.bytes_total == 0 {
                100.0
            } else {
                transfer.bytes_done as f64 * 100.0 / transfer.bytes_total as f64
            };
            println!(
                "{head}: {percent:5.1}%  {} / {}",
                human_size(transfer.bytes_done),
                human_size(transfer.bytes_total)
            );
        }
        TransferState::Done => {
            if transfer.resumed_bytes > 0 {
                println!(
                    "{head}: done ({}, continued after {} from an earlier attempt)",
                    human_size(transfer.bytes_total),
                    human_size(transfer.resumed_bytes)
                );
            } else {
                println!("{head}: done ({})", human_size(transfer.bytes_total));
            }
            for path in &transfer.saved_paths {
                println!("    saved {}", path.display());
            }
            if let Some(text) = &transfer.text {
                println!("    text: {text}");
            }
        }
        TransferState::Declined => println!("{head}: declined"),
        TransferState::Cancelled => println!("{head}: cancelled"),
        TransferState::Failed => {
            println!(
                "{head}: failed: {}",
                transfer.error.as_deref().unwrap_or("unknown error")
            );
            if transfer.resumable {
                match transfer.direction {
                    Direction::Send => {
                        println!("    send the same files again to continue where it stopped")
                    }
                    Direction::Receive => println!(
                        "    what arrived is kept; it continues if the sender sends the same files again"
                    ),
                }
            }
        }
    }
}

pub(crate) fn describe_visibility(state: &VisibilityState) -> String {
    match (state.mode, state.everyone_until) {
        (Visibility::Off, _) => "off (not announced, nothing is received)".to_string(),
        (Visibility::Mine, _) => "mine (only paired devices)".to_string(),
        (Visibility::Everyone, Some(until)) => {
            let left = until.saturating_sub(now_unix_ms()) / 1000;
            format!(
                "everyone (falls back to mine in {} min {:02} s)",
                left / 60,
                left % 60
            )
        }
        (Visibility::Everyone, None) => "everyone".to_string(),
    }
}

/// Split a command line into words, honouring double quotes.
pub(crate) fn split_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut pending = false;
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                pending = true;
            }
            c if c.is_whitespace() && !quoted => {
                if pending {
                    words.push(std::mem::take(&mut current));
                    pending = false;
                }
            }
            c => {
                current.push(c);
                pending = true;
            }
        }
    }
    if pending {
        words.push(current);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;
    use freedrop_core::{DeviceId, DeviceKind};

    fn device(seed: u8, name: &str) -> Device {
        Device::native(
            DeviceId::from_public_key(&[seed; 32]),
            name.into(),
            DeviceKind::Linux,
            Trust::Stranger,
            true,
        )
    }

    #[test]
    fn devices_are_found_by_id_prefix_or_name() {
        let devices = vec![device(1, "Laptop"), device(2, "Phone"), device(3, "phone")];
        let id = devices[0].id.to_string();
        assert_eq!(find_device(&devices, &id).unwrap().unwrap().name, "Laptop");
        assert_eq!(
            find_device(&devices, &id[..6]).unwrap().unwrap().name,
            "Laptop"
        );
        assert_eq!(
            find_device(&devices, "LAPTOP").unwrap().unwrap().name,
            "Laptop"
        );
        assert!(
            find_device(&devices, "phone").is_err(),
            "two devices share the name"
        );
        assert!(find_device(&devices, "tablet").unwrap().is_none());
        assert!(
            find_device(&devices, &id[..2]).unwrap().is_none(),
            "prefix too short"
        );
    }

    #[test]
    fn words_are_split_with_quotes() {
        assert_eq!(split_words("send bob a.txt"), ["send", "bob", "a.txt"]);
        assert_eq!(
            split_words(r#"send "My Phone"  "C:\some dir\a b.txt" "#),
            ["send", "My Phone", r"C:\some dir\a b.txt"]
        );
        assert_eq!(split_words(r#"text bob """#), ["text", "bob", ""]);
        assert!(split_words("   ").is_empty());
    }

    #[test]
    fn sizes_are_readable() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KiB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.0 GiB");
    }
}
