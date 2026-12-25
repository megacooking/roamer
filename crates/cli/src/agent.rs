//! `roamer agent`: the side that runs the apps.

use std::{
    io::{IsTerminal, Write},
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
};

use anyhow::{Context, Result, anyhow, bail};
use clap::{
    Arg, ArgMatches, Args, FromArgMatches, Subcommand, ValueEnum, builder::PossibleValuesParser,
};
#[cfg(any(target_os = "linux", windows))]
use roamer_core::agent::setup;
#[cfg(windows)]
use roamer_core::agent::windows::{
    WindowsBackend, account::Account, directory::prepare, streaming,
};
#[cfg(target_os = "linux")]
use roamer_core::agent::{
    backend::Encoder,
    linux::{LinuxBackend, Options, compositor},
    store::Snapping,
};
use roamer_core::{
    agent::{backend::Backend, fake::FakeBackend, server::Agent, store::Store},
    state::Side,
};
use roamer_protocol::{
    computer_name,
    message::AppId,
    pairing::{MAX_ATTEMPTS, VALID_FOR},
    video::{self, Kind, Setting, Settings},
};
use tracing_subscriber::EnvFilter;

#[cfg(any(target_os = "linux", windows))]
use crate::confirm;
use crate::directory;

/// Lets paired computers run apps on this one.
#[derive(Args)]
pub struct Arguments {
    /// Where the agent keeps its key, its paired clients and its published apps
    #[arg(
        id = "agent state",
        long = "state",
        global = true,
        value_name = "DIRECTORY"
    )]
    pub state: Option<PathBuf>,
    /// Only takes the place of the client's `--state`. Otherwise clap would add that here.
    #[arg(id = "state", long = "client-state", hide = true)]
    _client: Option<PathBuf>,
    /// How to run apps
    #[arg(long, global = true, hide = true, default_value = DEFAULT_BACKEND)]
    backend: BackendKind,
    /// The compositor [default: roamer-compositor beside this program, or in PATH]
    #[cfg(target_os = "linux")]
    #[arg(long, global = true, value_name = "PROGRAM")]
    compositor: Option<PathBuf>,
    /// Which GPU sessions use: auto, none, or the path of a render node
    #[cfg(target_os = "linux")]
    #[arg(long, global = true, default_value = "auto")]
    gpu: String,
    /// The most frames per second that a window can show [default: what the screen of the
    /// client shows, or 60 for FreeRDP]
    #[cfg(target_os = "linux")]
    #[arg(long, global = true, value_name = "NUMBER")]
    #[arg(value_parser = clap::value_parser!(u32).range(1..=1000))]
    max_fps: Option<u32>,
    /// The size of text in GTK apps, and of everything in Qt apps, in percent. For
    /// a client with a high-resolution screen. Other apps ignore it
    #[cfg(target_os = "linux")]
    #[arg(long, global = true, value_name = "PERCENT", default_value_t = 100)]
    #[arg(value_parser = clap::value_parser!(u16).range(100..=300))]
    scale: u16,
    #[command(subcommand)]
    command: Command,
}

const DEFAULT_BACKEND: &str = if cfg!(target_os = "linux") {
    "linux"
} else if cfg!(windows) {
    "windows"
} else {
    "fake"
};

#[derive(Clone, Copy, ValueEnum)]
enum BackendKind {
    /// Runs no apps. For trying out the protocol
    Fake,
    #[cfg(target_os = "linux")]
    Linux,
    #[cfg(windows)]
    Windows,
}

#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Switch {
    On,
    Off,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Who {
    /// This computer, the same way for every client
    Host,
    /// The desktop of the client, with its own settings. Windows follow the pointer
    /// at once, also on a slow network
    Client,
}

#[derive(Subcommand)]
enum Command {
    /// Run the service. It needs no window and no desktop
    Serve {
        /// The address and UDP port to listen on
        #[arg(long, default_value = "[::]:47600")]
        listen: SocketAddr,
    },
    /// Run as a Windows service. Only Windows can start this
    #[cfg(windows)]
    #[command(hide = true)]
    Service {
        #[arg(long, default_value = "[::]:47600")]
        listen: SocketAddr,
    },
    /// Show or choose the Windows account that runs the apps
    #[cfg(windows)]
    Account {
        /// For example COMPUTER\\name [default: yours, if none is chosen yet]
        account: Option<Account>,
    },
    /// Show or choose whether clients can use apps here without the Windows password.
    /// They see and control the apps on your screen, while you are signed in
    #[cfg(windows)]
    Stream {
        /// It is off until you turn it on
        allow: Option<Switch>,
    },
    /// Show the windows of apps to a client. Only the agent starts this
    #[cfg(windows)]
    #[command(name = streaming::COMMAND, hide = true)]
    ShowApps {
        #[arg(long, value_parser = Settings::from_argument)]
        encoder_settings: Settings,
        pipes: String,
        apps: Vec<String>,
    },
    /// Show or choose what encodes the video of apps, and how. All of it is H.264
    Encoder {
        /// A name from the list, or auto for the first that works
        #[cfg(target_os = "linux")]
        name: Option<String>,
        #[command(flatten)]
        changes: Changes,
        /// Go back to the defaults first
        #[arg(long)]
        reset: bool,
    },
    /// Show or choose who moves the windows that you drag, and snaps them to the edges
    /// of the screen. On a Wayland desktop, Roamer's own viewer always leaves it to
    /// the desktop
    #[cfg(target_os = "linux")]
    Snapping {
        /// It is the client until you change it
        who: Option<Who>,
    },
    /// List the apps on this computer, and which ones are published
    Apps,
    /// Let paired clients start an app
    Publish {
        #[arg(required = true, value_name = "APP")]
        apps: Vec<AppId>,
    },
    /// Stop letting clients start an app. Running sessions go on
    Unpublish {
        #[arg(required = true, value_name = "APP")]
        apps: Vec<AppId>,
    },
    /// Set the agent up, so that it runs by itself. Says first what it changes
    #[cfg(any(target_os = "linux", windows))]
    Setup {
        /// Undo it. This also forgets the paired computers
        #[arg(long)]
        undo: bool,
        /// Do not ask
        #[arg(long)]
        yes: bool,
        /// Whose apps these are, for example COMPUTER\\name [default: as before, or yours]
        #[cfg(windows)]
        #[arg(long)]
        account: Option<Account>,
        /// Let clients use apps without the Windows password. See: roamer agent stream
        /// [default: as before, or off]
        #[cfg(windows)]
        #[arg(long)]
        stream: Option<Switch>,
        /// Turn on Remote Desktop, or leave it as it is [default: as before, or on if this
        /// Windows has it]
        #[cfg(windows)]
        #[arg(long)]
        remote_desktop: Option<Switch>,
        /// Where to say how it went
        #[cfg(windows)]
        #[arg(long, hide = true)]
        report: Option<String>,
    },
    /// Show a one-time code for pairing a new client
    Pair,
    /// List the paired clients
    Clients,
    /// Remove a client. This disconnects it, and its sessions go on
    Unpair {
        /// The fingerprint from `clients`, or the start of it
        fingerprint: String,
    },
}

pub fn main(arguments: Arguments) -> Result<()> {
    let state = directory(arguments.state.clone(), Side::Agent)?;
    #[cfg(any(target_os = "linux", windows))]
    if matches!(arguments.command, Command::Setup { .. }) {
        return set_up(arguments.command);
    }
    // First of all, because Windows gives a service little time to report.
    #[cfg(windows)]
    if let Command::Service { listen } = arguments.command {
        return run_service(arguments, state, listen);
    }
    // It runs as the user, who may not read the files of the agent.
    #[cfg(windows)]
    if let Command::ShowApps {
        encoder_settings,
        pipes,
        apps,
    } = &arguments.command
    {
        return Ok(streaming::show_apps(pipes, encoder_settings, apps)?);
    }
    #[cfg(windows)]
    prepare(&state, arguments.state.is_some())?;
    let log = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(log)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();
    let store = Store::open(&state)?;

    let backend = make_backend(&arguments, &store)?;
    #[cfg(windows)]
    let noted = match arguments.command {
        Command::Account { .. } | Command::Stream { .. } if arguments.state.is_none() => {
            Some(store.clone())
        }
        _ => None,
    };
    tokio::runtime::Runtime::new()?.block_on(run(arguments.command, store, backend))?;
    #[cfg(windows)]
    if let Some(store) = noted {
        setup::note_changes(&store)?;
    }
    Ok(())
}

fn make_backend(arguments: &Arguments, store: &Store) -> Result<Arc<dyn Backend>> {
    Ok(match arguments.backend {
        BackendKind::Fake => Arc::new(FakeBackend::new(&[("fake.editor", "Fake Editor")])),
        #[cfg(target_os = "linux")]
        BackendKind::Linux => Arc::new(LinuxBackend::new(
            Options {
                compositor: arguments.compositor.clone().unwrap_or_else(compositor),
                gpu: arguments.gpu.clone(),
                max_fps: arguments.max_fps,
                scale_percent: arguments.scale,
            },
            store.clone(),
        )),
        #[cfg(windows)]
        BackendKind::Windows => Arc::new(WindowsBackend::new(store.clone())),
    })
}

async fn run(command: Command, store: Store, backend: Arc<dyn Backend>) -> Result<()> {
    match command {
        Command::Serve { listen } => serve(store, backend, listen, stop_signal()).await,
        #[cfg(any(target_os = "linux", windows))]
        Command::Setup { .. } => unreachable!("main has handled this one"),
        #[cfg(windows)]
        Command::Service { .. } | Command::ShowApps { .. } => {
            unreachable!("main has handled these")
        }
        #[cfg(windows)]
        Command::Stream { allow } => allow_streaming(&store, allow),
        #[cfg(windows)]
        Command::Account { account } => choose_account(&store, account),
        Command::Encoder {
            #[cfg(target_os = "linux")]
            name,
            changes,
            reset,
        } => {
            set_up_encoder(&store, &changes, reset)?;
            #[cfg(target_os = "linux")]
            choose_encoder(&store, backend.as_ref(), name).await?;
            show_encoder_settings(&store)
        }
        #[cfg(target_os = "linux")]
        Command::Snapping { who } => choose_snapping(&store, who),
        Command::Apps => apps(&store, backend.as_ref()).await,
        Command::Publish { apps } => publish(&store, backend.as_ref(), apps).await,
        Command::Unpublish { apps } => unpublish(&store, backend.as_ref(), &apps).await,
        Command::Pair => pair(&store),
        Command::Clients => clients(&store),
        Command::Unpair { fingerprint } => unpair(&store, &fingerprint),
    }
}

#[cfg(any(target_os = "linux", windows))]
fn set_up(command: Command) -> Result<()> {
    #[cfg(target_os = "linux")]
    let (Command::Setup { undo, yes }, choices) = (command, setup::Choices::default()) else {
        unreachable!("main calls this only for the setup")
    };
    #[cfg(windows)]
    let (undo, yes, choices, report) = match command {
        Command::Setup {
            undo,
            yes,
            account,
            stream,
            remote_desktop,
            report,
        } => {
            let before = setup::Choices::default();
            let is_on =
                |switch: Option<Switch>, before| switch.map_or(before, |it| it == Switch::On);
            let choices = setup::Choices {
                account: account.or(before.account),
                remote_desktop: is_on(remote_desktop, before.remote_desktop),
                stream: is_on(stream, before.stream),
            };
            (undo, yes, choices, report)
        }
        _ => unreachable!("main calls this only for the setup"),
    };
    let work = || match undo {
        true => setup::undo(),
        false => setup::set_up(&choices),
    };
    #[cfg(windows)]
    if let Some(name) = report {
        return Ok(setup::report(&name, &work())?);
    }
    if undo {
        println!(
            "This removes the service, its key, the paired computers and the list of apps. \
             What clients run here may end, and unsaved work in it is lost."
        );
    } else {
        println!("What Roamer needs to let other computers use the apps of this one:\n");
        for step in setup::steps(&choices)? {
            println!("{step}");
        }
    }
    if !yes && !confirm("Go on? [y/N] ")? {
        bail!("nothing has changed");
    }
    work()?;
    if undo {
        println!("Done. Nobody can use the apps of this computer any more.");
        return Ok(());
    }
    println!("The agent runs. Next:");
    println!("  See the apps:       roamer agent apps");
    println!("  Choose some:        roamer agent publish APP");
    println!("  Pair a computer:    roamer agent pair");
    Ok(())
}

#[cfg(windows)]
fn run_service(arguments: Arguments, state: PathBuf, listen: SocketAddr) -> Result<()> {
    let work = move |stopped: tokio::sync::oneshot::Receiver<()>| {
        let work = || -> Result<()> {
            prepare(&state, arguments.state.is_some())?;
            // A service has no terminal. The log starts again with the service.
            let log = std::fs::File::create(state.join("agent.log"))?;
            tracing_subscriber::fmt()
                .with_env_filter(EnvFilter::new("info"))
                .with_writer(std::sync::Mutex::new(log))
                .with_ansi(false)
                .init();
            std::panic::set_hook(Box::new(|panic| tracing::error!("{panic}")));
            let store = Store::open(&state)?;
            let backend = make_backend(&arguments, &store)?;
            let stop = async {
                let _ = stopped.await;
                Ok(())
            };
            tokio::runtime::Runtime::new()?.block_on(serve(store, backend, listen, stop))
        };
        let result = work();
        if let Err(error) = &result {
            tracing::error!("{error:#}");
        }
        result.is_ok()
    };
    roamer_core::agent::windows::service::run(work)
        .context("Windows starts this by itself. To try the agent by hand, use: serve")
}

#[cfg(windows)]
fn choose_account(store: &Store, account: Option<Account>) -> Result<()> {
    let (account, is_new) = match (account, store.account()?) {
        (Some(chosen), _) => (chosen, true),
        (None, Some(saved)) => (saved, false),
        (None, None) => (
            Account::current().context("could not find your account")?,
            true,
        ),
    };
    if is_new {
        store.set_account(account.clone())?;
    }
    println!("Apps run as {account}.");
    Ok(())
}

#[cfg(windows)]
fn allow_streaming(store: &Store, allow: Option<Switch>) -> Result<()> {
    if let Some(allow) = allow {
        store.set_streaming(allow == Switch::On)?;
    }
    if store.streaming()? {
        println!(
            "Paired clients can use the published apps without the Windows password, while \
             your account is signed in and the screen is unlocked. The apps open on this \
             screen, so whoever sits here sees them and what the client does in them. The \
             client also sees windows of these apps that you have opened here yourself.\n\n\
             The clients choose it with: roamer launch HOST APP --backend stream\n\
             Turn it off with: roamer agent stream off"
        );
    } else {
        println!(
            "Clients need the Windows password to use apps here. Turn on the way without it \
             with: roamer agent stream on"
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
async fn choose_encoder(store: &Store, backend: &dyn Backend, name: Option<String>) -> Result<()> {
    let encoders = backend.encoders().await?;
    match name.as_deref() {
        None => {}
        Some("auto") => store.set_encoder(None)?,
        Some(name) => {
            let known = encoders.iter().find(|encoder| encoder.name == name);
            let encoder = known.with_context(|| {
                format!("there is no encoder \"{name}\". List them with: roamer agent encoder")
            })?;
            if let Some(problem) = &encoder.problem
                && !encoder.only_settings
            {
                bail!("{name} does not work here: {problem}");
            }
            store.set_encoder(Some(name.to_owned()))?;
        }
    }
    let chosen = store.encoder()?;
    let first = encoders.iter().find(|encoder| encoder.problem.is_none());
    let first = first.or_else(|| encoders.iter().find(|encoder| encoder.only_settings));
    let first = first.map_or("nothing", |encoder| &encoder.name);
    let line = |name: &str, about: &str| {
        let is_chosen = name == chosen.as_deref().unwrap_or("auto");
        println!("{} {name:<8} {about}", if is_chosen { "*" } else { " " });
    };
    line("auto", &format!("The first that works, which is {first}"));
    for encoder in &encoders {
        let hardware = &encoder.hardware;
        match &encoder.problem {
            Some(problem) if encoder.only_settings => {
                let why = format!("{hardware}. Does not take all settings: {problem}");
                line(&encoder.name, &why);
            }
            Some(problem) => {
                line(
                    &encoder.name,
                    &format!("{hardware}. Does not work here: {problem}"),
                );
            }
            None => {
                let codecs = encoder.codecs.iter().map(|it| it.title());
                let codecs = codecs.collect::<Vec<_>>().join(", ");
                line(&encoder.name, &format!("{hardware}. {codecs}"));
            }
        }
    }
    let is_used = |encoder: &&Encoder| chosen.as_ref().is_none_or(|it| encoder.name == *it);
    let used: Vec<_> = encoders.iter().filter(is_used).collect();
    if used.iter().all(|it| it.problem.is_some()) && used.iter().any(|it| it.only_settings) {
        println!("\nNot all settings work, so those do not count.");
    }
    println!("\nChoose with: roamer agent encoder NAME\n");
    Ok(())
}

/// Changes all of them or none.
fn set_up_encoder(store: &Store, changes: &Changes, reset: bool) -> Result<()> {
    let old = store.encoder_settings()?;
    let mut new = if reset {
        Settings::default()
    } else {
        old.clone()
    };
    for (setting, value) in &changes.0 {
        let set = new.set(setting, value);
        set.map_err(|wrong| anyhow!("--{}: {wrong}", setting.name))?;
    }
    if new != old {
        store.set_encoder_settings(new)?;
    }
    Ok(())
}

fn show_encoder_settings(store: &Store) -> Result<()> {
    let settings = store.encoder_settings()?;
    let usual = Settings::default();
    for setting in video::settings() {
        let (value, default) = (settings.get(setting), usual.get(setting));
        let mut about = Vec::new();
        if value != default {
            let default = if default.is_empty() { "none" } else { &default };
            about.push(format!("changed from {default}"));
        }
        if let Some(option) = setting.excluded_by(&settings) {
            about.push(format!("does not count with {option}"));
        }
        let line = format!("  --{:<22} {value:<10} {}", setting.name, about.join(", "));
        println!("{}", line.trim_end());
    }
    println!(
        "\n{} Change it with, for example:\n  \
         roamer agent encoder --rate-control constant --bitrate 20000\n\
         What each one does: roamer agent encoder --help",
        video::COUNTS
    );
    Ok(())
}

/// The settings to change, with an option for each that there is.
struct Changes(Vec<(&'static Setting, String)>);

impl Args for Changes {
    fn augment_args(command: clap::Command) -> clap::Command {
        let usual = Settings::default();
        video::settings().fold(command, |command, setting| {
            let default = usual.get(setting);
            let default = if default.is_empty() {
                String::new()
            } else {
                format!(" [default: {default}]")
            };
            let arg = Arg::new(setting.name)
                .long(setting.name)
                .help_heading("Settings")
                .help(format!("{}{default}", setting.help))
                .allow_hyphen_values(true);
            command.arg(match setting.kind {
                Kind::Number { .. } => arg.value_name("NUMBER"),
                Kind::Choice(choices) => {
                    let names = choices.iter().map(|(name, _)| *name);
                    arg.value_name("NAME")
                        .value_parser(PossibleValuesParser::new(names))
                }
                Kind::Text => arg.value_name("NAME=VALUE …"),
            })
        })
    }

    fn augment_args_for_update(command: clap::Command) -> clap::Command {
        Self::augment_args(command)
    }
}

impl FromArgMatches for Changes {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        let given = |setting: &'static Setting| {
            let value = matches.get_one::<String>(setting.name)?;
            Some((setting, value.clone()))
        };
        Ok(Self(video::settings().filter_map(given).collect()))
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn choose_snapping(store: &Store, who: Option<Who>) -> Result<()> {
    if let Some(who) = who {
        store.set_snapping(match who {
            Who::Host => Snapping::Host,
            Who::Client => Snapping::Client,
        })?;
    }
    let chosen = store.snapping()?;
    for (who, about) in [
        (
            Snapping::Client,
            "The desktop of the client, with its own settings",
        ),
        (
            Snapping::Host,
            "This computer, the same way for every client",
        ),
    ] {
        let mark = if who == chosen { "*" } else { " " };
        println!("{mark} {:<8} {about}", who.name());
    }
    println!(
        "\n* moves the windows that you drag, and snaps them to the edges of the screen. This\n\
         counts for apps that start from now on. Choose with: roamer agent snapping client|host\n\n\
         On a Wayland desktop, Roamer's own viewer always leaves it to the desktop."
    );
    Ok(())
}

async fn serve(
    store: Store,
    backend: Arc<dyn Backend>,
    listen: SocketAddr,
    stop: impl Future<Output = Result<()>>,
) -> Result<()> {
    #[cfg(windows)]
    roamer_core::agent::windows::check_settings(&store);
    #[cfg(target_os = "linux")]
    if rustix::process::geteuid().is_root() {
        bail!("do not run the agent as root. Apps would run as root too");
    }
    let name = computer_name().unwrap_or_else(|| "host".to_owned());
    let agent = Agent::bind(store, backend, listen, name)?;
    tracing::info!(address = %agent.address()?, "listening");
    tokio::select! {
        () = agent.run() => {}
        result = stop => result?,
    }
    tracing::info!("stopping");
    agent.stop().await;
    Ok(())
}

async fn stop_signal() -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result?,
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}

async fn apps(store: &Store, backend: &dyn Backend) -> Result<()> {
    let published = store.published()?;
    let mut apps = backend.apps().await?;
    apps.sort_by(|a, b| a.name.cmp(&b.name));
    for app in &apps {
        let mark = if published.contains(&app.id) {
            "*"
        } else {
            " "
        };
        println!("{mark} {:<40} {}", app.id, app.name);
    }
    for gone in published
        .iter()
        .filter(|id| apps.iter().all(|app| app.id != **id))
    {
        println!("? {gone:<40} (published, but not installed)");
    }
    println!("\n* means published. Publish an app with: roamer agent publish APP");
    Ok(())
}

async fn publish(store: &Store, backend: &dyn Backend, apps: Vec<AppId>) -> Result<()> {
    let installed = backend.apps().await?;
    if let Some(missing) = apps
        .iter()
        .find(|id| installed.iter().all(|app| app.id != **id))
    {
        bail!("there is no app \"{missing}\". List them with: roamer agent apps");
    }
    for app in apps {
        backend.publish(&app).await?;
        println!("published {app}");
        store.publish(app)?;
    }
    Ok(())
}

async fn unpublish(store: &Store, backend: &dyn Backend, apps: &[AppId]) -> Result<()> {
    for app in apps {
        if !store.unpublish(app)? {
            bail!("\"{app}\" was not published");
        }
        backend.unpublish(app).await?;
        println!("unpublished {app}");
    }
    Ok(())
}

fn pair(store: &Store) -> Result<()> {
    let code = store.offer_pairing()?;
    let minutes = VALID_FOR.as_secs() / 60;
    println!("Pairing code: {}", code.show());
    println!("It works once, for {minutes} minutes and {MAX_ATTEMPTS} attempts.");
    println!("On the other computer, run: roamer pair ADDRESS-OF-THIS-COMPUTER");
    std::io::stdout().flush()?;
    Ok(())
}

fn clients(store: &Store) -> Result<()> {
    let clients = store.clients()?;
    if clients.is_empty() {
        println!("No client is paired. Pair one with: roamer agent pair");
    }
    for client in clients {
        println!("{}  {}", client.fingerprint, client.name);
    }
    Ok(())
}

fn unpair(store: &Store, start: &str) -> Result<()> {
    let clients = store.clients()?;
    let shown = clients.iter().map(|client| client.fingerprint.to_string());
    let matching: Vec<_> = shown.filter(|shown| shown.starts_with(start)).collect();
    match matching.as_slice() {
        [only] if !start.is_empty() => {
            store.unpair(only)?;
            println!("unpaired {only}");
            Ok(())
        }
        [] => bail!("no client's fingerprint starts with \"{start}\""),
        _ => bail!("\"{start}\" fits more than one client. Type more of the fingerprint"),
    }
}
