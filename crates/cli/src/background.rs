//! Shows an app from a process of its own, so that the terminal is free.

#[cfg(windows)]
mod windows;

use std::{
    io::Write,
    path::Path,
    process::{ExitStatus, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use roamer_core::client::{
    hosts::Hosts,
    viewer::{ViewError, show, viewers},
};
use roamer_protocol::message::{Session, SessionId};
use tokio::{io::AsyncReadExt, process::Command, time::sleep};

use crate::{Choice, find, find_session, login_refused, open, say_disconnected};

/// An app that still has sent almost nothing by then works, but shows little.
const PATIENCE: Duration = Duration::from_secs(10);

/// Starts `roamer show-detached`, and returns once that shows the app or fails.
pub async fn start(state: &Path, host: &str, session: &Session, choice: Choice) -> Result<()> {
    let choice = choice.to_possible_value().context("no such choice")?;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("--state")
        .arg(state)
        .args(["show-detached", "--", host])
        .arg(session.id.to_string())
        .arg(choice.get_name())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Neither Ctrl+C nor closing the terminal reaches it then.
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    windows::detach(&mut command);
    let mut child = command.spawn().context("could not start roamer again")?;
    let mut stdout = child.stdout.take().context("it has no output")?;
    let mut stderr = child.stderr.take().context("it has no output")?;
    let errors = tokio::spawn(async move {
        let mut errors = Vec::new();
        let _ = stderr.read_to_end(&mut errors).await;
        String::from_utf8_lossy(&errors).into_owned()
    });
    let (app, id) = (&session.app.name, &session.id);
    let shown = tokio::select! {
        read = stdout.read_u8() => read.is_ok(),
        () = sleep(PATIENCE) => true,
        result = tokio::signal::ctrl_c() => {
            result?;
            child.kill().await?;
            say_disconnected(host, session);
            return Ok(());
        }
    };
    if shown {
        println!("It stays open in the background. End it by closing its window, or with:");
        println!("  roamer close {host} {id}");
        return Ok(());
    }
    let status: ExitStatus = child.wait().await?;
    let errors = errors.await?;
    if !status.success() {
        bail!("{}", errors.trim().trim_start_matches("Error: "));
    }
    println!("{app} has ended.");
    Ok(())
}

/// Shows a session until its connection ends. Says so on the standard output once
/// the app is shown. Nobody reads what comes later.
pub async fn show_detached(
    hosts: &Hosts,
    host: &str,
    id: &SessionId,
    choice: Choice,
) -> Result<()> {
    let client = open(hosts, host).await?;
    let session = find_session(&client, host, id).await?;
    let viewers = viewers(find(hosts, host)?.fingerprint, choice.backend());
    let say_so = || {
        let mut stdout = std::io::stdout();
        let _ = stdout.write_all(b"\n").and_then(|()| stdout.flush());
    };
    let shown = show(&client, &session, &viewers, say_so).await;
    client.disconnect().await;
    match shown {
        Err(ViewError::LoginRefused) => Err(login_refused(host)),
        shown => Ok(shown?),
    }
}
