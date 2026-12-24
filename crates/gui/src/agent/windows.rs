//! The agent as a Windows service.

use std::{ffi::OsStr, io, sync::Arc};

use anyhow::Result;
use roamer_core::agent::{
    backend::Backend,
    store::Store,
    windows::{WindowsBackend, service::NAME, setup},
};
use roamer_setup::Step;
use tokio::task::spawn_blocking;
use windows_service::{
    service::{Service as Handle, ServiceAccess, ServiceState},
    service_manager::{ServiceManager, ServiceManagerAccess},
};

use super::Service;
use crate::work;

pub use roamer_core::agent::windows::has_remote_desktop;
pub use setup::{Choices, is_set_up};

/// What Windows answers if there is no such service.
const DOES_NOT_EXIST: i32 = 1060;

pub fn setup_steps(choices: &Choices) -> io::Result<Vec<Step>> {
    setup::steps(choices)
}

/// This window has no rights for it, so Windows asks the user.
pub async fn set_up(choices: Choices) -> io::Result<()> {
    setup::as_administrator(Some(choices)).await
}

pub async fn undo_setup() -> io::Result<()> {
    setup::as_administrator(None).await
}

pub async fn open_as_administrator() -> Result<()> {
    Ok(work::blocking(setup::open_window).await?)
}

pub fn backend(store: &Store) -> Arc<dyn Backend> {
    Arc::new(WindowsBackend::new(store.clone()))
}

pub fn account(store: &Store) -> Result<Option<String>> {
    Ok(store.account()?.map(|account| account.to_string()))
}

pub async fn service() -> Service {
    let state = with_service(ServiceAccess::QUERY_STATUS, |service| {
        Ok(service.query_status()?.current_state)
    });
    match state.await {
        Ok(ServiceState::Stopped | ServiceState::StopPending) => Service::Stopped,
        Ok(_) => Service::Running,
        Err(windows_service::Error::Winapi(error))
            if error.raw_os_error() == Some(DOES_NOT_EXIST) =>
        {
            Service::NotInstalled
        }
        Err(error) => Service::Unknown(error.to_string()),
    }
}

pub async fn start() -> Result<()> {
    let start = |service: Handle| service.start::<&OsStr>(&[]);
    Ok(with_service(ServiceAccess::START, start).await?)
}

pub async fn stop() -> Result<()> {
    let stop = |service: Handle| service.stop().map(drop);
    Ok(with_service(ServiceAccess::STOP, stop).await?)
}

async fn with_service<T: Send + 'static>(
    access: ServiceAccess,
    action: impl FnOnce(Handle) -> windows_service::Result<T> + Send + 'static,
) -> windows_service::Result<T> {
    let work = move || {
        let connect = ServiceManagerAccess::CONNECT;
        let manager = ServiceManager::local_computer(None::<&str>, connect)?;
        action(manager.open_service(NAME, access)?)
    };
    let done = spawn_blocking(work).await;
    done.expect("the work does not panic")
}
