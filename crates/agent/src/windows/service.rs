//! Runs the agent as a Windows service.
// The macro for the entry point contains unsafe code.
#![allow(unsafe_code)]

use std::{
    ffi::OsString,
    sync::{Mutex, OnceLock, PoisonError},
    time::Duration,
};

use tokio::sync::oneshot;
use windows_service::{
    define_windows_service,
    service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};

pub const NAME: &str = "RoamerAgent";

type Work = Box<dyn FnOnce(oneshot::Receiver<()>) -> bool + Send>;

/// Windows calls the entry point without a way to pass anything along.
static WORK: OnceLock<Mutex<Option<Work>>> = OnceLock::new();

define_windows_service!(entry_point, run_service);

/// Hands over to Windows until the service ends. `work` gets a signal when it
/// has to stop, and returns whether everything went well.
///
/// Fails if Windows has not started this program as a service.
pub fn run(
    work: impl FnOnce(oneshot::Receiver<()>) -> bool + Send + 'static,
) -> windows_service::Result<()> {
    let _ = WORK.set(Mutex::new(Some(Box::new(work))));
    service_dispatcher::start(NAME, entry_point)
}

fn run_service(_arguments: Vec<OsString>) {
    if let Err(error) = try_run_service() {
        tracing::error!(%error, "the service failed");
    }
}

fn try_run_service() -> windows_service::Result<()> {
    let (stop, stopped) = oneshot::channel();
    let stop = Mutex::new(Some(stop));
    let handler = move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let stop = stop.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(stop) = stop {
                let _ = stop.send(());
            }
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let status = service_control_handler::register(NAME, handler)?;
    let report = |current_state, controls_accepted, exit_code| {
        status.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state,
            controls_accepted,
            exit_code: ServiceExitCode::Win32(exit_code),
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        })
    };
    let accepted = ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN;
    report(ServiceState::Running, accepted, 0)?;
    let work = WORK.get().and_then(|work| {
        let mut work = work.lock().unwrap_or_else(PoisonError::into_inner);
        work.take()
    });
    let fine = work.is_some_and(|work| work(stopped));
    let nothing = ServiceControlAccept::empty();
    report(ServiceState::Stopped, nothing, u32::from(!fine))
}
