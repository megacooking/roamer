//! One session: a private directory, a compositor, a D-Bus session and the app.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs, io,
    os::{
        fd::OwnedFd,
        unix::{fs::DirBuilderExt, net::UnixListener},
    },
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use command_fds::{CommandFdExt, FdMapping};
use roamer_protocol::{
    identity::Fingerprint,
    message::{Session, SessionId},
    rdp, stream,
};
use rustix::process::{Pid, Signal, kill_process};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::UnixStream,
    process::{Child, ChildStdout, Command},
    sync::watch,
    time::{sleep, timeout},
};
use tracing::{info, warn};

use super::{
    Chosen, Options, Sessions,
    desktop::Launcher,
    lock,
    sound::{self, Sound},
};
use crate::agent::backend::BackendError;

const START_TIMEOUT: Duration = Duration::from_secs(15);
/// An app that fails within this time is reported to whoever launched it.
const EARLY_EXIT: Duration = Duration::from_millis(500);
/// How long programs get to end by themselves.
const END_TIMEOUT: Duration = Duration::from_secs(5);
/// A program that ends within this time may have left its window to a service.
const HAND_OVER: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(50);
const WAYLAND_SOCKET: &str = "wayland-0";
const LOG: &str = "compositor.log";
/// Set for the app only, so that its processes can be found in `/proc`.
const MARKER: &str = "ROAMER_SESSION";
/// These point at the host's own desktop or at the program that started the agent.
const NOT_INHERITED: [&str; 20] = [
    "DBUS_SESSION_BUS_ADDRESS",
    "DESKTOP_STARTUP_ID",
    "DISPLAY",
    "I3SOCK",
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "NOTIFY_SOCKET",
    "PIPEWIRE_NODE",
    "PIPEWIRE_REMOTE",
    "PIPEWIRE_RUNTIME_DIR",
    "PULSE_RUNTIME_PATH",
    "PULSE_SERVER",
    "PULSE_SINK",
    "PULSE_SOURCE",
    "SESSION_MANAGER",
    "SWAYSOCK",
    "WAYLAND_DISPLAY",
    "WAYLAND_SOCKET",
    "XAUTHORITY",
    "XDG_ACTIVATION_TOKEN",
];

/// Removes the directory when dropped.
struct Directory(PathBuf);

impl Drop for Directory {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            warn!(path = %self.0.display(), %error, "could not remove a session's files");
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Running,
    Ending,
    Ended,
}

pub struct Running {
    session: Session,
    rdp_socket: PathBuf,
    /// The connection in use. A new one replaces it.
    current: Mutex<Option<std::os::unix::net::UnixStream>>,
    state: watch::Sender<State>,
}

/// The processes of a session. If starting fails halfway, dropping this kills them.
struct Processes {
    marks: Marks,
    /// The number of the X11 display, for example `:1`. Empty if there is none.
    display: String,
    /// The compositor is a client of its Xwayland, too. Those do not keep a session.
    own_clients: usize,
    /// Something here encodes video.
    can_stream: bool,
    // Fields are dropped in this order, so the directory goes last.
    app: Option<Child>,
    /// Missing if the host has no PipeWire. Apps are silent then.
    sound: Option<Sound>,
    bus: Option<Child>,
    compositor: Child,
    directory: Directory,
}

impl Running {
    pub async fn start(
        options: &Options,
        chosen: &Chosen,
        launcher: Launcher,
        sessions: Sessions,
    ) -> Result<Arc<Self>, BackendError> {
        let started = Instant::now();
        let id = format!("{:08x}", rand::random::<u32>());
        let directory = make_directory(&id).map_err(failed("make a directory for the session"))?;
        let path = directory.0.clone();
        let rdp_socket = path.join("rdp");
        let listener = UnixListener::bind(&rdp_socket).map_err(failed("open a socket"))?;
        let certificate = write_certificate(&path)?;
        let pipe = sound::make_pipe(&path).map_err(failed("make a pipe for the sound"))?;
        let mut compositor =
            start_compositor(options, chosen, &launcher, &path, &pipe, listener.into())?;
        let ready = compositor.stdout.take().expect("it is piped");
        let mut processes = Processes {
            marks: Marks::new(&id, &path),
            display: String::new(),
            own_clients: 0,
            can_stream: true,
            app: None,
            sound: None,
            bus: None,
            compositor,
            directory,
        };
        if let Err(error) = processes.start(options, &launcher, &id, &pipe, ready).await {
            processes.end().await;
            return Err(error);
        }

        let details = rdp::Details {
            certificates: vec![certificate],
            program: "session".to_owned().try_into().expect("a valid name"),
            // The compositor has no login. The agent decides who may connect.
            account: None,
        };
        let streamed = || {
            let details = stream::Details {
                version: stream::VERSION,
                on_request: false,
            };
            details.into_connection()
        };
        let running = Arc::new(Self {
            session: Session {
                id: SessionId::try_from(id).expect("hexadecimal digits are valid"),
                app: launcher.app,
                connection: details.into_connection(),
                also: processes.can_stream.then(streamed).into_iter().collect(),
            },
            rdp_socket,
            current: Mutex::new(None),
            state: watch::Sender::new(State::Running),
        });
        let id = running.session.id.clone();
        lock(&sessions).insert(id.clone(), running.clone());
        info!(session = %id, app = %running.session.app.id, took = ?started.elapsed(), "started");
        let watched = running.clone();
        tokio::spawn(async move {
            processes.run_until(watched.state.subscribe()).await;
            // From here on nobody can connect, and then everything ends.
            lock(&sessions).remove(&id);
            processes.end().await;
            info!(session = %id, "ended");
            watched.state.send_replace(State::Ended);
        });
        Ok(running)
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Connects to the compositor and disconnects whoever was connected before.
    pub async fn attach(&self) -> Result<UnixStream, BackendError> {
        let could_not = failed("connect to the session");
        // The old connection has to be gone first, because the compositor serves only one.
        let previous = self.current().take();
        if let Some(previous) = previous {
            let _ = previous.shutdown(std::net::Shutdown::Both);
            sleep(POLL).await;
        }
        let stream = std::os::unix::net::UnixStream::connect(&self.rdp_socket);
        let stream = stream.map_err(&could_not)?;
        stream.set_nonblocking(true).map_err(&could_not)?;
        let copy = stream.try_clone().map_err(&could_not)?;
        *self.current() = Some(copy);
        UnixStream::from_std(stream).map_err(could_not)
    }

    pub fn ask_to_end(&self) {
        self.state.send_if_modified(|state| {
            let running = *state == State::Running;
            if running {
                *state = State::Ending;
            }
            running
        });
    }

    /// Ends the session and waits for it.
    pub async fn close(&self) {
        self.ask_to_end();
        let mut state = self.state.subscribe();
        // Fails only if the sender is gone, and `self` holds the sender.
        let _ = state.wait_for(|state| *state == State::Ended).await;
    }

    fn current(&self) -> std::sync::MutexGuard<'_, Option<std::os::unix::net::UnixStream>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub type Environment = BTreeMap<OsString, OsString>;

impl Processes {
    fn path(&self) -> &Path {
        &self.directory.0
    }

    async fn start(
        &mut self,
        options: &Options,
        launcher: &Launcher,
        id: &str,
        pipe: &Path,
        ready: ChildStdout,
    ) -> Result<(), BackendError> {
        self.wait_for_compositor(ready).await?;
        self.own_clients = clients(self.path(), &self.display);
        let environment = self.environment(options);
        self.start_bus(&environment).await?;
        match Sound::start(self.path(), pipe, &environment).await {
            Ok(sound) => self.sound = Some(sound),
            Err(error) => warn!(%error, "this session has no sound"),
        }
        self.start_app(&environment, launcher, id).await
    }

    /// Waits until apps can connect.
    async fn wait_for_compositor(&mut self, ready: ChildStdout) -> Result<(), BackendError> {
        let mut line = String::new();
        let mut ready = BufReader::new(ready);
        let read = timeout(START_TIMEOUT, ready.read_line(&mut line)).await;
        let problem = match read {
            Ok(Ok(_)) if line.starts_with("ready") => {
                for word in line.split_whitespace().skip(1) {
                    match word {
                        "no-video" => self.can_stream = false,
                        display => display.clone_into(&mut self.display),
                    }
                }
                if self.display.is_empty() {
                    warn!("this session has no Xwayland, so X11 apps cannot run");
                }
                if !self.can_stream {
                    warn!("nothing here encodes video, so apps are shown only over RDP");
                }
                return Ok(());
            }
            Ok(_) => "the compositor did not start",
            Err(_) => "the compositor took too long to start",
        };
        let log = fs::read_to_string(self.path().join(LOG)).unwrap_or_default();
        let last = log.lines().last().unwrap_or_default();
        warn!(last, "{problem}");
        Err(BackendError::Failed(problem.to_owned()))
    }

    /// What apps need to find their session.
    fn environment(&self, options: &Options) -> Environment {
        let mut environment = inherited_environment();
        let mut set = |name: &str, value: OsString| environment.insert(name.into(), value);
        set("XDG_RUNTIME_DIR", self.path().into());
        set("WAYLAND_DISPLAY", WAYLAND_SOCKET.into());
        if !self.display.is_empty() {
            set("DISPLAY", self.display.clone().into());
        }
        set("XDG_SESSION_TYPE", "wayland".into());
        set("DBUS_SESSION_BUS_ADDRESS", bus_address(self.path()));
        if options.scale_percent != 100 {
            let scale = format!("{:.2}", f32::from(options.scale_percent) / 100.0);
            set("GDK_DPI_SCALE", scale.clone().into());
            set("QT_SCALE_FACTOR", scale.into());
        }
        environment
    }

    async fn start_bus(&mut self, environment: &Environment) -> Result<(), BackendError> {
        let mut address = OsString::from("--address=");
        address.push(bus_address(self.path()));
        let bus = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--nosyslog"])
            .arg(address)
            .env_clear()
            .envs(environment)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(failed("start dbus-daemon"))?;
        self.bus = Some(bus);
        let started = Instant::now();
        while !self.path().join("bus").exists() {
            if started.elapsed() > START_TIMEOUT {
                return Err(BackendError::Failed("dbus-daemon did not start".to_owned()));
            }
            sleep(POLL).await;
        }
        Ok(())
    }

    async fn start_app(
        &mut self,
        environment: &Environment,
        launcher: &Launcher,
        id: &str,
    ) -> Result<(), BackendError> {
        let (program, arguments) = launcher
            .command
            .split_first()
            .ok_or_else(|| BackendError::Failed("the app has no command".to_owned()))?;
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let directory = launcher.directory.clone().or(home);
        let mut command = Command::new(program);
        command
            .args(arguments)
            .env_clear()
            .envs(environment)
            .env(MARKER, id)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .kill_on_drop(true);
        if let Some(directory) = directory {
            command.current_dir(directory);
        }
        let mut app = command.spawn().map_err(failed("start the app"))?;
        if let Ok(Ok(status)) = timeout(EARLY_EXIT, app.wait()).await
            && !status.success()
        {
            let detail = format!("{} ended at once ({status})", launcher.app.name);
            return Err(BackendError::Failed(detail));
        }
        self.app = Some(app);
        Ok(())
    }

    async fn run_until(&mut self, mut state: watch::Receiver<State>) {
        let app = app_ended(self.app.as_mut(), &self.marks, || {
            clients(&self.directory.0, &self.display) > self.own_clients
        });
        tokio::select! {
            status = self.compositor.wait() => {
                warn!(status = %show(status), "the compositor ended by itself");
            }
            _ = state.wait_for(|state| *state != State::Running) => {}
            () = app => {}
        }
    }

    async fn end(mut self) {
        // The app first, while its display and its bus are still there.
        let ours = |variable: &[u8]| self.marks.is_app(variable) || self.marks.is_service(variable);
        signal_all(ours, Signal::TERM);
        let started = Instant::now();
        while !processes_with(ours).is_empty() && started.elapsed() < END_TIMEOUT {
            // Collects the app itself, which otherwise stays in the list.
            if let Some(app) = &mut self.app {
                let _ = app.try_wait();
            }
            sleep(POLL).await;
        }
        signal_all(ours, Signal::KILL);
        // The compositor removes its X11 socket and lock file if it can end by itself.
        let sound = self.sound.iter_mut().flat_map(|sound| &mut sound.programs);
        for child in sound.chain(&mut self.bus).chain([&mut self.compositor]) {
            if let Some(pid) = child.id().and_then(|id| Pid::from_raw(id.cast_signed())) {
                let _ = kill_process(pid, Signal::TERM);
            }
            if timeout(END_TIMEOUT, child.wait()).await.is_err() {
                let _ = child.kill().await;
            }
        }
    }
}

/// How to recognize the processes of a session by their environment.
struct Marks {
    app: Vec<u8>,
    service: Vec<u8>,
}

impl Marks {
    fn new(id: &str, directory: &Path) -> Self {
        // dbus-daemon sets this for the services that it starts.
        let mut service = OsString::from("DBUS_STARTER_ADDRESS=");
        service.push(bus_address(directory));
        Self {
            app: format!("{MARKER}={id}").into_bytes(),
            service: service.into_encoded_bytes(),
        }
    }

    fn is_app(&self, variable: &[u8]) -> bool {
        variable == self.app
    }

    fn is_service(&self, variable: &[u8]) -> bool {
        // The bus adds its own ID after a comma.
        let rest = variable.strip_prefix(self.service.as_slice());
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(b","))
    }
}

/// An app can hand over to another process and end, so its children count too.
///
/// It can also hand over to a D-Bus service, as gnome-terminal does. Then the
/// session lasts as long as anything is connected to its displays.
async fn app_ended(app: Option<&mut Child>, marks: &Marks, has_clients: impl Fn() -> bool) {
    const CHECK: Duration = Duration::from_secs(1);
    let started = Instant::now();
    if let Some(app) = app {
        let _ = app.wait().await;
    }
    while !processes_with(|variable| marks.is_app(variable)).is_empty() {
        sleep(CHECK).await;
    }
    if started.elapsed() < HAND_OVER {
        while has_clients() {
            sleep(CHECK).await;
        }
    }
}

/// How many connections the displays of a session have.
fn clients(directory: &Path, display: &str) -> usize {
    let wayland = directory.join(WAYLAND_SOCKET);
    let x11 = format!("/tmp/.X11-unix/X{}", display.trim_start_matches(':'));
    let sockets = fs::read_to_string("/proc/net/unix").unwrap_or_default();
    count_clients(&sockets, &[&wayland.to_string_lossy(), &x11])
}

/// Reads `/proc/net/unix`. A connection has the state 03, and only the
/// server's end of it has a path.
fn count_clients(sockets: &str, paths: &[&str]) -> usize {
    let is_client = |line: &&str| {
        let mut fields = line.split_whitespace();
        let connected = fields.nth(5) == Some("03");
        let path = fields.nth(1).unwrap_or_default();
        connected && paths.contains(&path.trim_start_matches('@'))
    };
    sockets.lines().filter(is_client).count()
}

fn show(status: io::Result<ExitStatus>) -> String {
    status.map_or_else(|error| error.to_string(), |status| status.to_string())
}

pub(super) fn failed(what: &'static str) -> impl Fn(io::Error) -> BackendError {
    move |error| BackendError::Failed(format!("could not {what}: {error}"))
}

/// Makes a directory that no other user can open. That protects the sockets in
/// it, because the compositor lets in everyone who can reach its RDP socket.
fn make_directory(id: &str) -> io::Result<Directory> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|path| !path.is_empty());
    let runtime = runtime.ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is not set"))?;
    let all = Path::new(&runtime).join("roamer");
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700).recursive(true).create(&all)?;
    let path = all.join(id);
    builder.recursive(false).create(&path)?;
    Ok(Directory(path))
}

fn write_certificate(directory: &Path) -> Result<Fingerprint, BackendError> {
    let could_not = |error: rcgen::Error| {
        BackendError::Failed(format!("could not make an RDP certificate: {error}"))
    };
    let made = rcgen::generate_simple_self_signed(["session".to_owned()]).map_err(could_not)?;
    let write = |name, text| fs::write(directory.join(name), text);
    write("rdp.crt", made.cert.pem())
        .and_then(|()| write("rdp.key", made.signing_key.serialize_pem()))
        .map_err(failed("write the RDP certificate"))?;
    Ok(Fingerprint::of(made.cert.der()))
}

fn start_compositor(
    options: &Options,
    chosen: &Chosen,
    launcher: &Launcher,
    directory: &Path,
    sound: &Path,
    listener: OwnedFd,
) -> Result<Child, BackendError> {
    const LISTENER: i32 = 3;
    let log = fs::File::create(directory.join(LOG)).map_err(failed("write a log"))?;
    let mut command = Command::new(&options.compositor);
    command
        // An inherited socket, so that it opens none for the network.
        .args(["--rdp-fd", &LISTENER.to_string()])
        .args(["--socket", WAYLAND_SOCKET])
        .args(["--gpu", &options.gpu])
        .args(options.max_fps.map(|most| format!("--max-fps={most}")))
        .arg("--certificate")
        .arg(directory.join("rdp.crt"))
        .arg("--key")
        .arg(directory.join("rdp.key"))
        .arg("--sound")
        .arg(sound)
        .args(launcher.icon.as_ref().map(|icon| format!("--icon={icon}")))
        .args(["--snapping", chosen.snapping.name()])
        .args((chosen.encoder.as_ref()).map(|encoder| format!("--encoder={encoder}")))
        .args(["--encoder-settings", &chosen.encoder_settings.to_argument()])
        .env_clear()
        .envs(inherited_environment())
        .env("XDG_RUNTIME_DIR", directory)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(log)
        .kill_on_drop(true);
    let mapping = FdMapping {
        parent_fd: listener,
        child_fd: LISTENER,
    };
    let mapped = command.fd_mappings(vec![mapping]);
    mapped.map_err(|error| BackendError::Failed(error.to_string()))?;
    let program = options.compositor.display();
    command
        .spawn()
        .map_err(|error| BackendError::Failed(format!("could not start {program}: {error}")))
}

fn inherited_environment() -> Environment {
    let mut environment: Environment = std::env::vars_os().collect();
    environment.retain(|name, _| NOT_INHERITED.iter().all(|other| name != other));
    environment
}

fn bus_address(directory: &Path) -> OsString {
    let mut address = OsString::from("unix:path=");
    address.push(directory.join("bus"));
    address
}

/// Finds this user's processes that were started with a matching variable.
fn processes_with(matches: impl Fn(&[u8]) -> bool) -> Vec<Pid> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let found = entries.flatten().filter_map(|entry| {
        let pid = Pid::from_raw(entry.file_name().to_str()?.parse().ok()?)?;
        let environment = fs::read(entry.path().join("environ")).ok()?;
        let mut variables = environment.split(|byte| *byte == 0);
        variables.any(&matches).then_some(pid)
    });
    found.collect()
}

fn signal_all(matches: impl Fn(&[u8]) -> bool, signal: Signal) {
    for pid in processes_with(matches) {
        // It may have ended in the meantime.
        let _ = kill_process(pid, signal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_service_belongs_to_one_session() {
        let marks = Marks::new("1", Path::new("/run/s1"));
        assert!(marks.is_service(b"DBUS_STARTER_ADDRESS=unix:path=/run/s1/bus,guid=5"));
        assert!(!marks.is_service(b"DBUS_STARTER_ADDRESS=unix:path=/run/s12/bus,guid=5"));
        assert!(!marks.is_service(b"DBUS_STARTER_ADDRESS=unix:path=/run/s1/bus2"));
    }

    #[test]
    fn only_connections_count_as_clients() {
        let head = "Num RefCount Protocol Flags Type St Inode Path\n";
        let row =
            |state, path| format!("{head}0: 00000003 00000000 00000000 0001 {state} 7 {path}\n");
        let paths = ["/run/s1/wayland-0", "/tmp/.X11-unix/X1"];
        let count = |state, path| count_clients(&row(state, path), &paths);
        assert_eq!(count("03", "/run/s1/wayland-0"), 1);
        assert_eq!(count("03", "@/tmp/.X11-unix/X1"), 1);
        assert_eq!(count("01", "/run/s1/wayland-0"), 0);
        assert_eq!(count("03", "/tmp/.X11-unix/X12"), 0);
        assert_eq!(count("03", ""), 0);
        let both = row("03", paths[0]) + &row("03", paths[1]);
        assert_eq!(count_clients(&both, &paths), 2);
    }

    #[test]
    fn processes_are_found_by_a_whole_variable() {
        let mut child = std::process::Command::new("sleep")
            .arg("10")
            .env("ROAMER_TEST_MARK", "a1")
            .spawn()
            .unwrap();
        let pid = Pid::from_child(&child);
        let with = |wanted: &'static [u8]| processes_with(move |variable| variable == wanted);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(with(b"ROAMER_TEST_MARK=a1"), [pid]);
        assert!(with(b"ROAMER_TEST_MARK=a").is_empty());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(with(b"ROAMER_TEST_MARK=a1").is_empty());
    }
}
