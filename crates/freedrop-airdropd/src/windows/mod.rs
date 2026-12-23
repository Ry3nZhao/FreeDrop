//! The service on Windows: a LocalSystem service named `FreeDropAirDrop`,
//! its control pipe, and the platform behind it.

mod platform;
mod radio;
mod sys;

use std::ffi::OsString;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::windows::named_pipe::ServerOptions;
use tokio::sync::mpsc;
use tracing::{error, info};
use windows_service::service::{
    PowerEventParam, ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState,
    ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

pub use platform::{PROVIDER, Paths, WindowsPlatform};

use crate::catalog::{self, Found};
use crate::protocol::{Mode, PIPE_NAME};
use crate::service::Service;

pub const SERVICE_NAME: &str = "FreeDropAirDrop";

/// SYSTEM and administrators fully, interactive users read and write;
/// remote clients are refused separately.
const PIPE_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;IU)";

enum Control {
    Stop,
    Suspend,
}

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("service") => match service_dispatcher::start(SERVICE_NAME, ffi_service_main) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!(
                    "{e}\n\nfreedrop-airdropd is a Windows service, installed by FreeDrop's AirDrop \
                     component. `freedrop-airdropd devices` lists the Wi-Fi cards it would use."
                );
                ExitCode::FAILURE
            }
        },
        // Reads only: what the service would make of this computer.
        Some("devices") => devices(),
        Some("console") => {
            init_logging(false);
            let (tx, rx) = mpsc::unbounded_channel();
            let _ = ctrlc_stop(tx);
            run(rx);
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!(
                "unknown command {other}; use `devices`, `console` or nothing (as a service)"
            );
            ExitCode::FAILURE
        }
    }
}

fn devices() -> ExitCode {
    let devices = match sys::devices() {
        Ok(devices) => devices,
        Err(e) => {
            eprintln!("could not list devices: {e}");
            return ExitCode::FAILURE;
        }
    };
    for device in &devices {
        if device
            .hardware_ids
            .iter()
            .any(|id| catalog::parse_id(id).is_some_and(|(_, vendor, _)| is_wifi_vendor(vendor)))
        {
            let driver = sys::driver(&device.instance_id).unwrap_or_default();
            println!(
                "{}\n  driver: {} ({})",
                device.instance_id,
                driver.provider.as_deref().unwrap_or("-"),
                driver.inf.as_deref().unwrap_or("-")
            );
        }
    }
    match catalog::find(&devices) {
        Found::Card {
            entry, hardware_id, ..
        } => {
            println!(
                "\nAirDrop card: {} ({hardware_id}), radio {}, {:?}",
                entry.name,
                entry.backend.name(),
                entry.support
            );
            ExitCode::SUCCESS
        }
        Found::None(reason) => {
            println!("\nNo AirDrop card: {reason}");
            ExitCode::from(2)
        }
    }
}

fn is_wifi_vendor(vendor: u16) -> bool {
    matches!(
        vendor,
        0x8086 | 0x10EC | 0x14C3 | 0x17CB | 0x14E4 | 0x168C | 0x0BDA | 0x2357
    )
}

define_windows_service!(ffi_service_main, service_main);

fn service_main(_args: Vec<OsString>) {
    init_logging(true);
    let (tx, rx) = mpsc::unbounded_channel();
    let handler = move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = tx.send(Control::Stop);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::PowerEvent(PowerEventParam::Suspend) => {
            let _ = tx.send(Control::Suspend);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::PowerEvent(_) | ServiceControl::Interrogate => {
            ServiceControlHandlerResult::NoError
        }
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let status = match service_control_handler::register(SERVICE_NAME, handler) {
        Ok(status) => status,
        Err(e) => {
            error!("could not register the service handler: {e}");
            return;
        }
    };
    let set = |state, accept| {
        let _ = status.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: accept,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::from_secs(30),
            process_id: None,
        });
    };
    set(
        ServiceState::Running,
        ServiceControlAccept::STOP
            | ServiceControlAccept::SHUTDOWN
            | ServiceControlAccept::POWER_EVENT,
    );
    run(rx);
    set(ServiceState::Stopped, ServiceControlAccept::empty());
}

/// Serves the control pipe until told to stop, then gives the card back.
fn run(mut control: mpsc::UnboundedReceiver<Control>) {
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(e) => {
            error!("no runtime: {e}");
            return;
        }
    };
    runtime.block_on(async move {
        let paths = match Paths::detect() {
            Ok(paths) => paths,
            Err(e) => {
                error!("{e}");
                return;
            }
        };
        info!(
            "FreeDrop AirDrop service {} starting",
            env!("CARGO_PKG_VERSION")
        );
        let service = Service::start(WindowsPlatform { paths }, Mode::OnDemand).await;
        let security = match sys::Security::from_sddl(PIPE_SDDL) {
            Ok(security) => Arc::new(security),
            Err(e) => {
                error!("pipe security: {e}");
                return;
            }
        };
        let listener = tokio::spawn(listen(service.clone(), security));
        while let Some(Control::Suspend) = control.recv().await {
            service.suspend().await;
        }
        listener.abort();
        service.suspend().await;
        info!("stopped");
    });
}

async fn listen(service: Arc<Service<WindowsPlatform>>, security: Arc<sys::Security>) {
    let mut options = ServerOptions::new();
    options
        .first_pipe_instance(true)
        .reject_remote_clients(true);
    let mut server = match security.create_pipe(&options, PIPE_NAME) {
        Ok(server) => server,
        Err(e) => {
            error!("could not create {PIPE_NAME}: {e}");
            return;
        }
    };
    options.first_pipe_instance(false);
    loop {
        if let Err(e) = server.connect().await {
            error!("pipe: {e}");
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        let connected = server;
        server = match security.create_pipe(&options, PIPE_NAME) {
            Ok(next) => next,
            Err(e) => {
                error!("could not create {PIPE_NAME}: {e}");
                return;
            }
        };
        tokio::spawn(crate::server::serve(service.clone(), connected));
    }
}

fn init_logging(to_file: bool) {
    let filter = tracing_subscriber::EnvFilter::try_from_env("FREEDROP_AIRDROPD_LOG")
        .unwrap_or_else(|_| "info".into());
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(!to_file);
    let file = to_file
        .then(|| Paths::detect().ok())
        .flatten()
        .and_then(|paths| {
            std::fs::create_dir_all(&paths.state).ok()?;
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(paths.state.join("service.log"))
                .ok()
        });
    match file {
        Some(file) => {
            let _ = builder.with_writer(std::sync::Mutex::new(file)).try_init();
        }
        None => {
            let _ = builder.try_init();
        }
    }
}

fn ctrlc_stop(tx: mpsc::UnboundedSender<Control>) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("ctrl-c".into())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            runtime.block_on(async {
                let _ = tokio::signal::ctrl_c().await;
            });
            let _ = tx.send(Control::Stop);
        })?;
    Ok(())
}
