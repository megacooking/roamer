//! Shows `rdp` sessions with xfreerdp3.

use std::{
    net::SocketAddr,
    process::Stdio,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use roamer_protocol::{message::Session, rdp};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};
use tracing::debug;

use crate::viewer::{ViewError, Viewer};

/// If xfreerdp3 fails within this time, it has probably never shown anything.
const STARTUP: Duration = Duration::from_secs(2);

/// Runs `xfreerdp3` from the search path.
#[derive(Debug, Default)]
pub struct XFreeRdp;

#[async_trait]
impl Viewer for XFreeRdp {
    fn backend(&self) -> &'static str {
        rdp::BACKEND
    }

    async fn view(&self, session: &Session, local: SocketAddr) -> Result<(), ViewError> {
        let details = serde_json::from_value(session.connection.details.clone());
        let details = details.map_err(|error| ViewError::BadDetails(error.to_string()))?;
        let mut child = Command::new("xfreerdp3")
            .arg("/args-from:stdin")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| {
                let hint = "On Debian it is in the package freerdp3-x11";
                ViewError::Viewer(format!("could not start xfreerdp3: {error}. {hint}"))
            })?;
        let options = options(&details, local).join("\n") + "\n";
        if let Some(mut stdin) = child.stdin.take() {
            // If xfreerdp3 is already gone, its exit status says more than this error.
            let _ = stdin.write_all(options.as_bytes()).await;
        }
        // It reports harmless things as errors, so they only go to the log.
        if let Some(stderr) = child.stderr.take() {
            let mut lines = BufReader::new(stderr).lines();
            tokio::spawn(async move {
                while let Ok(Some(line)) = lines.next_line().await {
                    debug!("{line}");
                }
            });
        }
        let started = Instant::now();
        let failed = |error| ViewError::Viewer(format!("lost track of xfreerdp3: {error}"));
        let status = child.wait().await.map_err(failed)?;
        debug!(%status, "xfreerdp3 ended");
        // It also reports failure when a session that worked has ended.
        if !status.success() && started.elapsed() < STARTUP {
            let hint = "Set RUST_LOG=roamer_client_core=debug to see why";
            let text = format!("xfreerdp3 could not show the app ({status}). {hint}");
            return Err(ViewError::Viewer(text));
        }
        Ok(())
    }
}

/// One option per line, as `/args-from` wants it. Other users can see the
/// arguments of a program, and this way there are none to see.
fn options(details: &rdp::Details, local: SocketAddr) -> Vec<String> {
    vec![
        format!("/v:{local}"),
        format!("/app:program:{}", details.program.as_str()),
        // Refuses every other certificate, and never asks.
        format!("/cert:deny,fingerprint:sha256:{}", details.certificate),
        "/sec:tls".to_owned(),
        // Weston has no login. The agent decides who may connect.
        "/u:session".to_owned(),
        "/p:".to_owned(),
        "+clipboard".to_owned(),
        // It would open a UDP connection beside the encrypted one.
        "-multitransport".to_owned(),
        "/log-level:ERROR".to_owned(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_the_certificate_and_keeps_to_the_local_port() {
        let certificate = "ab".repeat(32);
        let json = serde_json::json!({ "certificate": certificate, "program": "session" });
        let details: rdp::Details = serde_json::from_value(json).unwrap();
        let options = options(&details, "127.0.0.1:5000".parse().unwrap());
        assert!(options.contains(&"/v:127.0.0.1:5000".to_owned()));
        let pin = format!("/cert:deny,fingerprint:sha256:{certificate}");
        assert!(options.contains(&pin));
        assert!(options.contains(&"-multitransport".to_owned()));
        assert!(options.iter().all(|option| !option.contains('\n')));
    }
}
