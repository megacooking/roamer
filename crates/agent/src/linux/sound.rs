//! The sound of a session.
//!
//! Every session has a PipeWire of its own, which knows no sound card, so apps
//! never play on the host's own speakers. Its only output is a pipe. This reads
//! the pipe and passes the sound on to Weston, which sends it over RDP.

use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use rustix::{
    fs::{CWD, FileType, Mode, mknodat},
    pipe::fcntl_setpipe_size,
};
use socket2::SockRef;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixStream, unix::pipe},
    process::{Child, Command},
    task::JoinHandle,
    time::{Instant, sleep},
};
use tracing::{debug, warn};

use super::session::Environment;

/// What PipeWire writes and Weston sends: 16 bits, two channels.
const BYTES_PER_FRAME: usize = 4;
const START_TIMEOUT: Duration = Duration::from_secs(5);
/// Each holds about a tenth of a second. Larger ones would only add delay when
/// the network is slow, because sound that is late has no use.
const BUFFER: usize = 16 * 1024;

/// Every message to Weston has a header of this size.
const HEADER: usize = 72;
/// The message that carries sound. It is the header's first number.
const TRANSFER: u32 = 1;
/// Where the header has the number of bytes that follow.
const LENGTH_AT: usize = 8;

/// Where Weston takes the sound. It opens this only while a client is connected.
pub fn weston_socket(directory: &Path) -> PathBuf {
    directory.join("weston-sound")
}

/// Dropping this ends the programs.
pub struct Sound {
    pub programs: [Child; 2],
    relay: JoinHandle<()>,
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.relay.abort();
    }
}

impl Sound {
    pub async fn start(directory: &Path, environment: &Environment) -> io::Result<Self> {
        let output = directory.join("sound");
        mknodat(CWD, &output, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0)?;
        // Newer versions of PipeWire want this ending.
        let settings = directory.join("pipewire.conf");
        fs::write(&settings, pipewire_settings(&output))?;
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

        // Opened for writing too, so that it never ends.
        let output = pipe::OpenOptions::new()
            .read_write(true)
            .open_receiver(output)?;
        fcntl_setpipe_size(&output, BUFFER)?;
        let relay = relay(output, weston_socket(directory));
        Ok(Self {
            programs: [wireplumber, pipewire],
            relay: tokio::spawn(async move {
                if let Err(error) = relay.await {
                    warn!(%error, "a session has lost its sound");
                }
            }),
        })
    }
}

/// Passes sound on for as long as the session runs. While no client is
/// connected, the sound is thrown away.
async fn relay(mut output: pipe::Receiver, weston: PathBuf) -> io::Result<()> {
    let mut connection: Option<UnixStream> = None;
    let mut message = vec![0; HEADER + BUFFER];
    let mut filled = 0;
    loop {
        filled += output.read(&mut message[HEADER + filled..]).await?;
        // Weston ends if it gets a part of a frame.
        let whole = filled - filled % BYTES_PER_FRAME;
        if connection.is_none() {
            connection = connect(&weston).await;
        }
        if let Some(stream) = connection.as_mut().filter(|_| whole > 0) {
            let length = u32::try_from(whole).expect("the buffer is small");
            message[..4].copy_from_slice(&TRANSFER.to_ne_bytes());
            message[LENGTH_AT..LENGTH_AT + 4].copy_from_slice(&length.to_ne_bytes());
            if let Err(error) = stream.write_all(&message[..HEADER + whole]).await {
                debug!(%error, "the client is gone, and the sound with it");
                connection = None;
            }
        }
        message.copy_within(HEADER + whole..HEADER + filled, HEADER);
        filled -= whole;
    }
}

async fn connect(weston: &Path) -> Option<UnixStream> {
    let stream = UnixStream::connect(weston).await.ok()?;
    let _ = SockRef::from(&stream).set_send_buffer_size(BUFFER);
    Some(stream)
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

#[cfg(test)]
mod tests {
    use std::io::Write;

    use tokio::{net::UnixListener, time::timeout};

    use super::*;

    async fn receive(stream: &mut UnixStream) -> Vec<u8> {
        let mut header = [0; HEADER];
        stream.read_exact(&mut header).await.unwrap();
        assert_eq!(header[..4], TRANSFER.to_ne_bytes());
        let length = u32::from_ne_bytes(header[LENGTH_AT..LENGTH_AT + 4].try_into().unwrap());
        let mut sound = vec![0; length as usize];
        stream.read_exact(&mut sound).await.unwrap();
        sound
    }

    #[tokio::test]
    async fn whole_frames_reach_every_client_that_comes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sound");
        mknodat(CWD, &path, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0).unwrap();
        let output = pipe::OpenOptions::new()
            .read_write(true)
            .open_receiver(&path)
            .unwrap();
        let mut app = fs::OpenOptions::new().write(true).open(&path).unwrap();
        let weston = weston_socket(directory.path());
        let relay = tokio::spawn(relay(output, weston.clone()));
        let pause = || sleep(Duration::from_millis(50));

        app.write_all(b"nobody there").unwrap();
        pause().await;
        for client in ["one", "two"] {
            let listener = UnixListener::bind(&weston).unwrap();
            app.write_all(b"abcdef").unwrap();
            let (mut stream, _) = timeout(Duration::from_secs(5), listener.accept())
                .await
                .expect(client)
                .unwrap();
            assert_eq!(receive(&mut stream).await, b"abcd");
            app.write_all(b"gh").unwrap();
            assert_eq!(receive(&mut stream).await, b"efgh");
            // This client leaves. What is played before the next one is lost.
            drop((stream, listener));
            fs::remove_file(&weston).unwrap();
            app.write_all(b"lost").unwrap();
            pause().await;
        }
        assert!(!relay.is_finished());
        relay.abort();
    }
}
