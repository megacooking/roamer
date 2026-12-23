//! The sound of a session.
//!
//! Every session has a PipeWire of its own, which knows no sound card, so apps
//! never play on the host's own speakers. Its only output is a pipe. The
//! compositor reads that and sends the sound over RDP.

use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use rustix::fs::{CWD, FileType, Mode, mknodat};
use tokio::{
    process::{Child, Command},
    time::{Instant, sleep},
};

use super::session::Environment;

const START_TIMEOUT: Duration = Duration::from_secs(5);
/// Dropping this ends the programs.
pub struct Sound {
    pub programs: [Child; 2],
}

/// Makes the pipe, in the directory of the session.
pub fn make_pipe(directory: &Path) -> io::Result<PathBuf> {
    let pipe = directory.join("sound");
    mknodat(CWD, &pipe, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0)?;
    Ok(pipe)
}

impl Sound {
    /// `output` is the pipe from [`make_pipe`].
    pub async fn start(
        directory: &Path,
        output: &Path,
        environment: &Environment,
    ) -> io::Result<Self> {
        // Newer versions of PipeWire want this ending.
        let settings = directory.join("pipewire.conf");
        fs::write(&settings, pipewire_settings(output))?;
        let config = directory.join("config");
        let profile = config.join("wireplumber/wireplumber.conf.d");
        fs::create_dir_all(&profile)?;
        fs::write(profile.join("roamer.conf"), WIREPLUMBER_PROFILE)?;

        let start = |program: &str, arguments: &[&OsStr]| {
            Command::new(program)
                .args(arguments)
                .env_clear()
                .envs(environment)
                // The user's own settings are for the sound cards of the host.
                .env("XDG_CONFIG_HOME", &config)
                .env("XDG_STATE_HOME", directory.join("state"))
                // Nothing here needs it, and it would start the portals.
                .env("DBUS_SESSION_BUS_ADDRESS", "disabled:")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(|error| io::Error::new(error.kind(), format!("{program}: {error}")))
        };
        let mut pipewire = start("pipewire", &["-c".as_ref(), settings.as_ref()])?;
        let started = Instant::now();
        while !directory.join("pulse/native").exists() {
            if let Some(status) = pipewire.try_wait()? {
                return Err(io::Error::other(format!("pipewire ended ({status})")));
            }
            if started.elapsed() > START_TIMEOUT {
                return Err(io::Error::other("pipewire took too long to start"));
            }
            sleep(Duration::from_millis(10)).await;
        }
        // It connects apps to the output.
        let wireplumber = start("wireplumber", &["-p".as_ref(), "roamer".as_ref()])?;
        Ok(Self {
            programs: [wireplumber, pipewire],
        })
    }
}

/// `policy` connects apps to outputs and leaves the hardware alone. The rest
/// keeps it from remembering anything and from asking the desktop.
const WIREPLUMBER_PROFILE: &str = "\
wireplumber.profiles = {
  roamer = {
    inherits = [ policy, mixin.stateless ]
    support.portal-permissionstore = disabled
    script.client.access-portal = disabled
  }
}
";

fn pipewire_settings(output: &Path) -> String {
    // A path in this format is a string as in JSON.
    let output = serde_json::Value::from(output.to_string_lossy());
    format!(
        "\
context.properties = {{ core.daemon = true, core.name = pipewire-0 }}
context.spa-libs = {{
  audio.convert.* = audioconvert/libspa-audioconvert
  support.* = support/libspa-support
}}
context.modules = [
  {{ name = libpipewire-module-rt, flags = [ ifexists nofail ] }}
  {{ name = libpipewire-module-protocol-native }}
  {{ name = libpipewire-module-metadata }}
  {{ name = libpipewire-module-spa-node-factory }}
  {{ name = libpipewire-module-client-node }}
  {{ name = libpipewire-module-access }}
  {{ name = libpipewire-module-adapter }}
  {{ name = libpipewire-module-link-factory }}
  {{ name = libpipewire-module-session-manager }}
  {{ name = libpipewire-module-protocol-pulse
    args = {{ server.address = [ \"unix:native\" ] }} }}
  {{ name = libpipewire-module-pipe-tunnel
    args = {{
      tunnel.mode = sink
      pipe.filename = {output}
      audio.format = S16LE
      audio.rate = 44100
      audio.channels = 2
      audio.position = [ FL FR ]
      stream.props = {{ node.name = roamer, node.description = \"Your computer\" }}
    }} }}
]
context.objects = [
  {{ factory = spa-node-factory
    args = {{
      factory.name = support.node.driver
      node.name = Dummy-Driver
      node.group = pipewire.dummy
      priority.driver = 200000
    }} }}
]
"
    )
}
