//! The agent as a systemd user service.

use std::{io, sync::Arc};

use anyhow::{Context, Result, bail};
use roamer_core::agent::{
    backend::Backend,
    linux::{LinuxBackend, Options, compositor, setup},
    store::Store,
};
use roamer_setup::Step;
use tokio::process::Command;

use super::Service;
use crate::work;

pub use setup::{Choices, UNIT, is_set_up};

pub fn setup_steps(choices: &Choices) -> io::Result<Vec<Step>> {
    setup::steps(choices)
}

pub async fn set_up(choices: Choices) -> io::Result<()> {
    work::blocking(move || setup::set_up(&choices)).await
}

pub async fn undo_setup() -> io::Result<()> {
    work::blocking(setup::undo).await
}

/// Only lists apps here. The service starts them, with its own options.
pub fn backend(store: &Store) -> Arc<dyn Backend> {
    Arc::new(LinuxBackend::new(
        Options {
            compositor: compositor(),
            gpu: "auto".to_owned(),
            max_fps: 60,
            scale_percent: 100,
        },
        store.clone(),
    ))
}

/// Apps run as the user who runs the agent.
pub fn account(_: &Store) -> Result<Option<String>> {
    Ok(None)
}

pub async fn service() -> Service {
    let properties = ["show", "--property=LoadState,ActiveState", UNIT];
    match systemctl(&properties).await {
        Ok(output) => read(&output),
        Err(error) => Service::Unknown(format!("{error:#}")),
    }
}

pub async fn start() -> Result<()> {
    systemctl(&["start", UNIT]).await.map(drop)
}

pub async fn stop() -> Result<()> {
    systemctl(&["stop", UNIT]).await.map(drop)
}

async fn systemctl(arguments: &[&str]) -> Result<String> {
    let command = Command::new("systemctl")
        .arg("--user")
        .args(arguments)
        .output();
    let output = command.await.context("could not run systemctl")?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn read(properties: &str) -> Service {
    let get = |name: &str| {
        let line = |line: &str| {
            line.strip_prefix(name)?
                .strip_prefix('=')
                .map(str::to_owned)
        };
        properties.lines().find_map(line).unwrap_or_default()
    };
    match (get("LoadState").as_str(), get("ActiveState").as_str()) {
        ("not-found", _) => Service::NotInstalled,
        ("loaded", "active" | "activating" | "reloading") => Service::Running,
        ("loaded", "inactive" | "failed" | "deactivating") => Service::Stopped,
        (load, active) => Service::Unknown(format!("systemd says {load}, {active}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_of_the_unit_is_understood() {
        for (properties, service) in [
            ("LoadState=loaded\nActiveState=active\n", Service::Running),
            ("ActiveState=inactive\nLoadState=loaded\n", Service::Stopped),
            ("LoadState=loaded\nActiveState=failed\n", Service::Stopped),
            (
                "LoadState=not-found\nActiveState=inactive\n",
                Service::NotInstalled,
            ),
        ] {
            assert_eq!(read(properties), service);
        }
        assert!(matches!(read("LoadState=masked"), Service::Unknown(_)));
    }
}
