//! Shows apps to Roamer's own viewer, without Remote Desktop.
//!
//! The service runs outside of all desktops, so it cannot see any window. It starts the
//! apps in the session of the user, and for each connection this program once more, also
//! there and as the user. That one sends the windows of the apps, see
//! `roamer_windows_host`.

use std::{
    env,
    io::{self, Write},
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll},
    time::{Duration, Instant},
};

use roamer_protocol::{
    message::{App, AppId},
    video::Settings,
};
use roamer_windows_host::Apps;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader, Lines, ReadBuf},
    net::windows::named_pipe::NamedPipeServer,
};
use tracing::{debug, error, info};
use tracing_subscriber::EnvFilter;

use super::{
    process::{self, Job, Pipes, Process, Program, User},
    start_menu::Launcher,
};
use crate::agent::{backend::BackendError, store::Store};

/// The line in the log of the other program that says that it is ready.
pub const READY: &str = "ready";
/// The name of the command for it, after `agent`.
pub const COMMAND: &str = "show-apps";
/// How long a program may take to hand over to another one.
const HANDS_OVER: Duration = Duration::from_secs(5);

/// The apps that were started for this session.
pub struct Streamed {
    /// Says whether the owner still allows it.
    store: Store,
    session: u32,
    user: User,
    apps: Mutex<Vec<Arc<Running>>>,
    /// What shows them, for the newest connection.
    shows: Mutex<Option<Arc<Process>>>,
}

struct Running {
    app: App,
    /// It and all that it has started.
    job: Job,
    /// The file of the program.
    path: String,
    at: Instant,
}

impl Running {
    /// Whether it has handed over to a program that runs elsewhere, as Notepad does.
    fn is_elsewhere(&self, running: &[String]) -> bool {
        let name = Path::new(&self.path).file_name();
        let name = name.map(|name| name.to_string_lossy().to_lowercase());
        self.job.is_empty() && name.is_some_and(|name| running.contains(&name))
    }
}

fn failed(what: &str) -> impl Fn(io::Error) -> BackendError {
    move |error| BackendError::Failed(format!("could not {what}: {error}"))
}

impl Streamed {
    pub fn new(store: Store, session: u32) -> Result<Self, BackendError> {
        let user = User::of(session).map_err(failed("act for the user"))?;
        Ok(Self {
            store,
            session,
            user,
            apps: Mutex::default(),
            shows: Mutex::default(),
        })
    }

    fn apps(&self) -> Vec<Arc<Running>> {
        let apps = self.apps.lock().unwrap_or_else(PoisonError::into_inner);
        apps.clone()
    }

    pub fn start(&self, launcher: &Launcher) -> Result<(), BackendError> {
        let what = format!("start {}", launcher.app.name);
        let job = Job::new(&self.user).map_err(failed(&what))?;
        let program = Program {
            path: &launcher.program,
            arguments: &launcher.arguments,
            job: Some(&job),
            is_app: true,
        };
        process::start(&self.user, &program).map_err(failed(&what))?;
        let running = Running {
            app: launcher.app.clone(),
            job,
            path: launcher.program.to_string_lossy().into_owned(),
            at: Instant::now(),
        };
        let mut apps = self.apps.lock().unwrap_or_else(PoisonError::into_inner);
        apps.push(Arc::new(running));
        Ok(())
    }

    /// Whether any of the apps still runs.
    pub fn runs(&self) -> bool {
        let apps = self.apps();
        apps.iter()
            .any(|it| !it.job.is_empty() || it.at.elapsed() < HANDS_OVER)
            || {
                // If Windows does not say what runs, nothing is lost by asking again.
                let running = process::running(self.session).unwrap_or_default();
                apps.iter().any(|it| it.is_elsewhere(&running))
            }
    }

    /// Ends the apps, but not what runs elsewhere. Returns the names of those.
    pub fn end(&self) -> io::Result<Vec<String>> {
        self.disconnect();
        let running = process::running(self.session)?;
        let mut left = Vec::new();
        for it in self.apps() {
            if it.is_elsewhere(&running) {
                left.push(it.app.name.clone());
            } else {
                it.job.end()?;
            }
        }
        Ok(left)
    }

    /// The apps go on.
    pub fn disconnect(&self) {
        let shows = self.shows.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(shows) = shows.as_ref() {
            shows.end();
        }
    }

    /// The client learns from the end of its connection that the apps have ended, or that
    /// the owner has turned this off.
    async fn end_with_apps(self: Arc<Self>, shows: Arc<Process>) {
        while shows.runs() {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if !self.runs() || !self.store.streaming().unwrap_or_default() {
                shows.end();
            }
        }
    }

    /// Shows the apps to a new client. An older one loses its connection.
    pub async fn show(self: &Arc<Self>) -> Result<Shows, BackendError> {
        let failed = failed("show the apps");
        let pipes = Pipes::new(&self.user).map_err(&failed)?;
        let settings = self.store.encoder_settings().map_err(|error| {
            BackendError::Failed(format!("could not read the settings for video: {error}"))
        })?;
        // As programs on Windows read their arguments. Nothing in it ends with a backslash.
        let settings = settings.to_argument().replace('"', "\\\"");
        let mut arguments = format!(
            "agent {COMMAND} --encoder-settings \"{settings}\" {}",
            pipes.name()
        );
        for it in self.apps() {
            // A path cannot contain quotes.
            arguments += &format!(" {} \"{}\"", it.job.name(), it.path);
        }
        let program = Program {
            path: &env::current_exe().map_err(&failed)?,
            arguments: &arguments,
            job: None,
            is_app: false,
        };
        let shows = Arc::new(process::start(&self.user, &program).map_err(&failed)?);
        let guard = Guard(shows.clone());
        pipes.wait_for(&shows).await.map_err(&failed)?;
        let mut log = BufReader::new(pipes.log).lines();
        // It says at once whether it can see the desktop.
        let mut last = "it has ended".to_owned();
        loop {
            match log.next_line().await {
                Ok(Some(line)) if line == READY => break,
                Ok(Some(line)) => last = line,
                Ok(None) | Err(_) => return Err(BackendError::Failed(last)),
            }
        }
        tokio::spawn(copy_log(log));
        tokio::spawn(self.clone().end_with_apps(shows.clone()));
        let old = {
            let mut current = self.shows.lock().unwrap_or_else(PoisonError::into_inner);
            current.replace(shows)
        };
        if let Some(old) = old {
            old.end();
        }
        Ok(Shows {
            input: pipes.input,
            output: pipes.output,
            _guard: guard,
        })
    }
}

/// What the other program does. `apps` are the names of the jobs, each with the path of
/// the program in it.
pub fn show_apps(pipes: &str, settings: &Settings, apps: &[String]) -> io::Result<()> {
    let [from, to, log] = process::open_pipes(pipes)?;
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("info"))
        .with_writer(Mutex::new(log.try_clone()?))
        .with_ansi(false)
        .without_time()
        .init();
    std::panic::set_hook(Box::new(|panic| error!("{panic}")));
    let (pairs, _) = apps.as_chunks::<2>();
    let jobs = pairs.iter().map(|[job, _]| process::open_job(job));
    let programs: Vec<_> = pairs.iter().map(|[_, program]| program).collect();
    let work = jobs.collect::<io::Result<_>>().map_err(anyhow::Error::from);
    let work = work.and_then(|jobs| {
        let apps = Apps::new(jobs, &programs);
        roamer_windows_host::run(apps, settings, from, to, || {
            let _ = writeln!(&log, "{READY}");
            let settings = settings.to_argument();
            info!(settings, "Media Foundation encodes video");
        })
    });
    if let Err(error) = work {
        writeln!(&log, "{error:#}")?;
    }
    Ok(())
}

/// The apps that have to be started, by their IDs.
pub fn launchers(wanted: &[AppId], mut published: Vec<Launcher>) -> Vec<Launcher> {
    published.retain(|launcher| wanted.contains(&launcher.app.id));
    published
}

async fn copy_log(mut lines: Lines<BufReader<NamedPipeServer>>) {
    while let Ok(Some(line)) = lines.next_line().await {
        info!("{line}");
    }
    debug!("nothing shows the apps any more");
}

/// The way to the program that shows the apps. Dropping this ends it.
pub struct Shows {
    input: NamedPipeServer,
    output: NamedPipeServer,
    _guard: Guard,
}

struct Guard(Arc<Process>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.end();
    }
}

impl AsyncRead for Shows {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match Pin::new(&mut self.output).poll_read(context, buffer) {
            // This is how a pipe ends in Windows.
            Poll::Ready(Err(error)) if error.kind() == io::ErrorKind::BrokenPipe => {
                Poll::Ready(Ok(()))
            }
            read => read,
        }
    }
}

impl AsyncWrite for Shows {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.input).poll_write(context, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.input).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.input).poll_shutdown(context)
    }
}
