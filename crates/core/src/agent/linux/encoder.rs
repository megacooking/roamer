//! What can encode the video of apps on this computer.
//!
//! Only the compositor knows the encoders, so it is asked. The agent keeps the name
//! of the chosen one in its [`Store`](crate::agent::store::Store).

use std::{path::Path, process::Stdio, time::Duration};

use roamer_protocol::video::{Codec, Settings};
use tokio::{process::Command, time::timeout};

use crate::agent::backend::{BackendError, Encoder};

/// It tries each of them. A GPU that sleeps needs a moment to wake up.
const PATIENCE: Duration = Duration::from_secs(20);

/// Says which encoders there are, and whether they work with these settings.
pub async fn find(
    compositor: &Path,
    gpu: &str,
    settings: &Settings,
) -> Result<Vec<Encoder>, BackendError> {
    let program = compositor.display();
    let failed = |why: &dyn std::fmt::Display| {
        BackendError::Failed(format!("could not ask {program}: {why}"))
    };
    let asked = Command::new(compositor)
        .args(["encoders", "--gpu", gpu])
        .args(["--encoder-settings", &settings.to_argument()])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = timeout(PATIENCE, asked).await;
    let output = output.map_err(|_| failed(&"it does not answer"))?;
    let output = output.map_err(|error| failed(&error))?;
    if !output.status.success() {
        return Err(failed(&String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(read(&String::from_utf8_lossy(&output.stdout)))
}

fn read(lines: &str) -> Vec<Encoder> {
    let encoder = |line: &str| {
        let mut parts = line.splitn(5, '\t').map(str::to_owned);
        Some(Encoder {
            name: parts.next()?,
            hardware: parts.next()?,
            problem: parts.next().filter(|problem| !problem.is_empty()),
            only_settings: parts.next().is_some_and(|part| part == "settings"),
            codecs: codecs(&parts.next().unwrap_or_default()),
        })
    };
    lines.lines().filter_map(encoder).collect()
}

fn codecs(names: &str) -> Vec<Codec> {
    let codec = |name| Codec::ALL.into_iter().find(|it| it.name() == name);
    names.split(',').filter_map(codec).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_of_the_compositor_is_understood() {
        let encoder = |name: &str, hardware: &str, problem: Option<&str>| Encoder {
            name: name.to_owned(),
            hardware: hardware.to_owned(),
            problem: problem.map(str::to_owned),
            only_settings: problem == Some("no such option"),
            codecs: match problem {
                Some(_) => Vec::new(),
                None => vec![Codec::Hevc, Codec::H264],
            },
        };
        assert_eq!(
            read(
                "nvenc\tNVIDIA GPUs\topen it: no\t\t\nvaapi\tOthers\tno such option\tsettings\t\n\
                 x264\tThe CPU\t\t\thevc,h264\n"
            ),
            [
                encoder("nvenc", "NVIDIA GPUs", Some("open it: no")),
                encoder("vaapi", "Others", Some("no such option")),
                encoder("x264", "The CPU", None),
            ]
        );
    }

    #[tokio::test]
    async fn a_missing_compositor_is_named() {
        let error = find(
            Path::new("/no/roamer-compositor"),
            "auto",
            &Settings::default(),
        )
        .await;
        assert!(
            error
                .unwrap_err()
                .to_string()
                .contains("/no/roamer-compositor")
        );
    }
}
