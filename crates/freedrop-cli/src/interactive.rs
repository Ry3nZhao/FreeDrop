//! `freedrop run`: stay online, print events, take commands from stdin.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use freedrop_core::{
    Direction, Event, IncomingRequest, Node, PairingState, Transfer, TransferId, TransferState,
    Visibility,
};
use tokio::sync::mpsc;

use crate::AcceptPolicy;
use crate::util::{
    describe_items, describe_visibility, find_device, print_devices, print_transfer_line, short,
    split_words, trust_label,
};

const HELP: &str = "\
commands:
  y | n [transfer]            accept / decline the oldest (or the given) request
  devices                     list nearby devices
  send <device> <path>...     send files or folders
  text <device> <text>        send text
  cancel <transfer>           cancel a transfer
  resend <transfer>           send a failed transfer again, from where it stopped
  transfers                   list transfers of this session
  pair                        show a pairing code
  join <code>                 enter the code shown on another device
  unpair                      abort pairing
  my                          list paired devices
  remove <device>|self        remove a paired device / leave the group
  visibility [off|mine|everyone]
  clipboard [on|off]          show clipboard sharing status / flip the switch
  id                          show this device
  quit";

struct Shell {
    node: Node,
    policy: AcceptPolicy,
    /// Requests waiting for `y`/`n`, oldest first.
    pending: VecDeque<TransferId>,
    /// Throttle for progress lines.
    last_progress: Instant,
}

/// One line about the state of clipboard sharing.
fn describe_clipboard(node: &Node) -> String {
    use freedrop_core::ClipboardState;

    let status = node.clipboard_status();
    let switch = if status.enabled { "on" } else { "off" };
    match status.state {
        ClipboardState::Stopped => "not started (use --clipboard)".to_string(),
        ClipboardState::Unsupported => format!(
            "unavailable - {}",
            status.reason.unwrap_or_else(|| "unsupported".into())
        ),
        ClipboardState::Running => {
            let last = match status.last_sync_at {
                Some(at) => format!(
                    "last content exchanged {} s ago",
                    freedrop_core::now_unix_ms().saturating_sub(at) / 1000
                ),
                None => "no content exchanged yet".to_string(),
            };
            format!(
                "sharing with my devices via the {} backend, switch {switch}, limit {} bytes, {last}",
                status.backend.unwrap_or_default(),
                status.max_bytes
            )
        }
    }
}

pub(crate) async fn run(node: Node, policy: AcceptPolicy) -> Result<ExitCode> {
    let me = node.get_self();
    println!("{} ({}) is online", me.name, me.id);
    println!(
        "visibility: {}",
        describe_visibility(&node.get_visibility())
    );
    println!("downloads:  {}", node.get_settings().download_dir.display());
    println!("clipboard:  {}", describe_clipboard(&node));
    println!("type `help` for commands, Ctrl+C to quit");

    // Read stdin on a plain thread: a blocked console read must not keep the
    // async runtime from shutting down.
    let (line_tx, mut lines) = mpsc::unbounded_channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines() {
            let Ok(line) = line else { break };
            if line_tx.send(line).is_err() {
                break;
            }
        }
    });

    let mut events = node.subscribe();
    let mut shell = Shell {
        node: node.clone(),
        policy,
        pending: VecDeque::new(),
        last_progress: Instant::now(),
    };
    let mut stdin_open = true;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            line = lines.recv(), if stdin_open => match line {
                Some(line) => {
                    match shell.command(&line).await {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(err) => println!("error: {err:#}"),
                    }
                }
                // stdin closed (for example when started from a script):
                // keep serving until interrupted.
                None => stdin_open = false,
            },
            event = events.recv() => match event {
                Ok(event) => shell.event(event),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                    println!("({missed} events skipped)");
                }
                Err(_) => break,
            },
        }
    }
    println!("shutting down");
    node.shutdown().await;
    Ok(ExitCode::SUCCESS)
}

impl Shell {
    fn event(&mut self, event: Event) {
        match event {
            Event::DevicesChanged(devices) => {
                let online: Vec<String> = devices
                    .iter()
                    .filter(|device| device.online)
                    .map(|device| format!("{} [{}]", device.name, trust_label(device.trust)))
                    .collect();
                if online.is_empty() {
                    println!("[devices] nobody nearby");
                } else {
                    println!("[devices] nearby: {}", online.join(", "));
                }
            }
            Event::IncomingRequest(request) => self.incoming(request),
            Event::TransferUpdated(transfer) => self.transfer(transfer),
            Event::PairingState(state) => match state {
                PairingState::Idle => println!("[pairing] stopped"),
                PairingState::Hosting { code, .. } => {
                    println!(
                        "[pairing] code {code} - enter it on the other device within 5 minutes"
                    );
                }
                PairingState::Joining => println!("[pairing] looking for the other device..."),
                PairingState::Completed { device } => {
                    println!("[pairing] paired with {} ({})", device.name, device.id);
                }
                PairingState::Failed { reason } => println!("[pairing] failed: {reason}"),
            },
            Event::VisibilityChanged(state) => {
                println!("[visibility] {}", describe_visibility(&state));
            }
            Event::ProtocolsChanged(statuses) => {
                for status in statuses {
                    println!(
                        "[protocol] {}: {:?}",
                        status.protocol.as_str(),
                        status.state
                    );
                }
            }
        }
    }

    fn incoming(&mut self, request: IncomingRequest) {
        let transfer = &request.transfer;
        let id = transfer.id.to_string();
        println!(
            "[request {}] {} ({}) wants to send: {}",
            short(&id),
            request.peer.name,
            trust_label(request.peer.trust),
            describe_items(transfer)
        );
        if request.identity_changed {
            println!("    WARNING: same name as a device seen before, but a different key");
        }
        if let Some(code) = &request.verification_code {
            println!("    compare this code with the sender's screen: {code}");
        }
        if let Some(preview) = &request.text_preview {
            println!("    preview: {preview}");
        }
        if let Some(thumbnail) = &request.thumbnail {
            println!(
                "    (with a {} thumbnail, {} bytes)",
                thumbnail.mime,
                thumbnail.data.len()
            );
        }
        match self.policy {
            AcceptPolicy::Ask => {
                self.pending.push_back(transfer.id);
                println!("    accept? type `y` or `n`");
            }
            AcceptPolicy::All => {
                println!("    accepting (--accept all)");
                let _ = self.node.respond_incoming(transfer.id, true);
            }
            AcceptPolicy::None => {
                println!("    declining (--accept none)");
                let _ = self.node.respond_incoming(transfer.id, false);
            }
        }
    }

    fn transfer(&mut self, transfer: Transfer) {
        if transfer.state.is_final() {
            self.pending.retain(|id| *id != transfer.id);
            print_transfer_line(&transfer);
            return;
        }
        match transfer.state {
            // Outgoing offers are announced by the command that created
            // them, incoming ones by the request prompt.
            TransferState::Waiting => {
                if transfer.direction == Direction::Receive && transfer.bytes_done == 0 {
                    // Auto-accepted transfers show up when data flows.
                }
            }
            _ => {
                if self.last_progress.elapsed() >= Duration::from_secs(1)
                    || transfer.bytes_done == 0
                {
                    self.last_progress = Instant::now();
                    print_transfer_line(&transfer);
                }
            }
        }
    }

    fn transfer_by_prefix(&self, prefix: &str) -> Result<TransferId> {
        let prefix = prefix.to_lowercase();
        let matches: Vec<TransferId> = self
            .node
            .list_transfers()
            .into_iter()
            .map(|transfer| transfer.id)
            .filter(|id| id.to_string().starts_with(&prefix))
            .collect();
        match matches.as_slice() {
            [one] => Ok(*one),
            [] => bail!("no transfer starts with {prefix:?}"),
            _ => bail!("{prefix:?} matches several transfers"),
        }
    }

    fn device(&self, spec: &str) -> Result<freedrop_core::Device> {
        find_device(&self.node.list_devices(), spec)?
            .with_context(|| format!("no device matches {spec:?}"))
    }

    fn answer(&mut self, accept: bool, which: Option<&String>) -> Result<()> {
        let id = match which {
            Some(prefix) => self.transfer_by_prefix(prefix)?,
            None => *self.pending.front().context("no request is waiting")?,
        };
        self.pending.retain(|other| *other != id);
        self.node.respond_incoming(id, accept)?;
        Ok(())
    }

    /// Run one command. Returns false to quit.
    async fn command(&mut self, line: &str) -> Result<bool> {
        let words = split_words(line);
        let Some((command, args)) = words.split_first() else {
            return Ok(true);
        };
        match (command.to_lowercase().as_str(), args) {
            ("help" | "?", _) => println!("{HELP}"),
            ("quit" | "exit" | "q", _) => return Ok(false),
            ("y" | "yes" | "accept", rest) => self.answer(true, rest.first())?,
            ("n" | "no" | "decline", rest) => self.answer(false, rest.first())?,
            ("devices" | "ls", _) => print_devices(&self.node.list_devices()),
            ("my", _) => print_devices(&self.node.list_my_devices()),
            ("clipboard", []) => println!("clipboard: {}", describe_clipboard(&self.node)),
            ("clipboard", [switch]) => {
                let mut settings = self.node.get_settings();
                settings.clipboard_sync = match switch.to_lowercase().as_str() {
                    "on" => true,
                    "off" => false,
                    other => bail!("expected on or off, not {other:?}"),
                };
                self.node.set_settings(settings)?;
                println!("clipboard: {}", describe_clipboard(&self.node));
            }
            ("id", _) => {
                let me = self.node.get_self();
                println!("{} ({}, {})", me.name, me.id, me.kind.as_str());
            }
            ("transfers", _) => {
                let transfers = self.node.list_transfers();
                if transfers.is_empty() {
                    println!("(no transfers)");
                }
                for transfer in transfers {
                    print_transfer_line(&transfer);
                }
            }
            ("send", [device, paths @ ..]) if !paths.is_empty() => {
                let device = self.device(device)?;
                let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
                let id = self.node.send_files(device.id, paths).await?;
                println!("[{}] offered to {}", short(&id.to_string()), device.name);
            }
            ("text", [device, text @ ..]) if !text.is_empty() => {
                let device = self.device(device)?;
                let id = self.node.send_text(device.id, text.join(" ")).await?;
                println!("[{}] offered to {}", short(&id.to_string()), device.name);
            }
            ("cancel", [prefix]) => {
                let id = self.transfer_by_prefix(prefix)?;
                self.node.cancel_transfer(id)?;
            }
            ("resend", [prefix]) => {
                let id = self.transfer_by_prefix(prefix)?;
                let again = self.node.resend_transfer(id).await?;
                println!("[{}] offered again", short(&again.to_string()));
            }
            ("pair", _) => {
                self.node.pairing_start()?;
            }
            ("unpair", _) => self.node.pairing_cancel(),
            ("join", [code]) => {
                // Joining takes a while; keep the prompt responsive.
                let node = self.node.clone();
                let code = code.clone();
                tokio::spawn(async move {
                    let _ = node.pairing_join(&code).await;
                });
            }
            ("remove", [device]) => {
                let target = if device.eq_ignore_ascii_case("self") {
                    self.node.get_self().id
                } else {
                    find_device(&self.node.list_my_devices(), device)?
                        .with_context(|| format!("no paired device matches {device:?}"))?
                        .id
                };
                self.node.remove_device(target).await?;
                println!("removed {target}");
            }
            ("visibility", []) => {
                println!(
                    "visibility: {}",
                    describe_visibility(&self.node.get_visibility())
                );
            }
            ("visibility", [mode]) => {
                let mode = match mode.to_lowercase().as_str() {
                    "off" => Visibility::Off,
                    "mine" => Visibility::Mine,
                    "everyone" => Visibility::Everyone,
                    other => bail!("unknown visibility {other:?} (off, mine, everyone)"),
                };
                self.node.set_visibility(mode);
            }
            _ => println!("unknown or incomplete command; type `help`"),
        }
        Ok(true)
    }
}
