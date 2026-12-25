//! Shows `stream` sessions with `roamer-viewer`.
//!
//! The viewer never touches the network. The messages of the session go through its
//! standard input and output.

use std::{io, path::PathBuf, process::Stdio, time::Duration};

use async_trait::async_trait;
use roamer_protocol::{
    message::{Connection, Session},
    stream,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, BufReader, join},
    process::Command,
    time::timeout,
};
use tracing::debug;

use crate::client::{
    Client,
    viewer::{OnShown, ViewError, Viewer},
};

#[cfg(not(windows))]
const PROGRAM: &str = "roamer-viewer";
#[cfg(windows)]
const PROGRAM: &str = "roamer-viewer.exe";
/// How long it may take to look at the desktop. A busy one is slow to answer.
const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
/// How long it may take to stop after the host has ended the connection.
const STOP_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub struct Streaming {
    /// The user has chosen this.
    pub is_asked_for: bool,
}

/// It comes with this program, so it is first looked for in the same place.
fn program() -> PathBuf {
    let beside = std::env::current_exe().ok();
    let beside = beside.map(|this| this.with_file_name(PROGRAM));
    let beside = beside.filter(|path| path.is_file());
    beside.unwrap_or_else(|| PROGRAM.into())
}

fn could_not_start(error: &io::Error) -> ViewError {
    ViewError::Viewer(format!("could not start {PROGRAM}: {error}"))
}

/// Its log goes to ours. Returns the last line, which says why it has failed.
async fn log(from: impl AsyncRead + Unpin, shown: OnShown) -> Option<String> {
    let mut lines = BufReader::new(from).lines();
    let (mut last, mut shown) = (None, Some(shown));
    while let Ok(Some(line)) = lines.next_line().await {
        if line == stream::SHOWN {
            if let Some(shown) = shown.take() {
                shown();
            }
            continue;
        }
        debug!("{line}");
        last = Some(line);
    }
    last
}

#[async_trait]
impl Viewer for Streaming {
    fn backend(&self) -> &str {
        stream::BACKEND
    }

    async fn ready(&self, connection: &Connection) -> Result<(), ViewError> {
        let details = serde_json::from_value(connection.details.clone());
        let details: stream::Details =
            details.map_err(|error| ViewError::BadDetails(error.to_string()))?;
        if details.version != stream::VERSION {
            let (theirs, ours) = (details.version, stream::VERSION);
            let (older, where_to) = if theirs < ours {
                ("host", "there")
            } else {
                ("client", "here")
            };
            let text = format!(
                "the {older} is older, so update Roamer {where_to} (the host has version \
                 {theirs} of the messages, and this has {ours})"
            );
            return Err(ViewError::BadDetails(text));
        }
        if details.on_request && !self.is_asked_for {
            let text = "this host uses Roamer's own viewer only if you choose \"stream\"";
            return Err(ViewError::Viewer(text.to_owned()));
        }
        let mut check = Command::new(program());
        check.arg("check").stdin(Stdio::null()).kill_on_drop(true);
        let checked = timeout(CHECK_TIMEOUT, check.output()).await;
        let checked = checked.unwrap_or_else(|late| Err(late.into()));
        let checked = checked.map_err(|error| could_not_start(&error))?;
        if !checked.status.success() {
            let reason = String::from_utf8_lossy(&checked.stderr);
            return Err(ViewError::Viewer(reason.trim().to_owned()));
        }
        Ok(())
    }

    async fn view(
        &self,
        client: &Client,
        session: &Session,
        _: &Connection,
        shown: OnShown,
    ) -> Result<(), ViewError> {
        let mut child = Command::new(program())
            .args(["show", session.app.id.as_str()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| could_not_start(&error))?;
        let (Some(to_viewer), Some(from_viewer), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            unreachable!("they are pipes")
        };
        let log = tokio::spawn(log(stderr, shown));
        let streaming = client.stream(session.id.clone()).await?;
        let failed = |error| ViewError::Viewer(format!("lost track of {PROGRAM}: {error}"));
        let status = tokio::select! {
            status = child.wait() => status,
            carried = streaming.carry(join(from_viewer, to_viewer)) => {
                debug!(?carried, "the connection has ended");
                match timeout(STOP_TIMEOUT, child.wait()).await {
                    Ok(status) => status,
                    Err(_) => return child.kill().await.map_err(failed),
                }
            }
        };
        let status = status.map_err(failed)?;
        if status.success() {
            return Ok(());
        }
        let reason = log.await.ok().flatten().unwrap_or_default();
        let text = format!("{PROGRAM} could not show the app ({status}). {reason}");
        Err(ViewError::Viewer(text.trim_end().to_owned()))
    }
}
