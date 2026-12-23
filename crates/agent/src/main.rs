//! The `roamer-agent` command.

#[cfg(windows)]
use std::path::Path;
use std::{
    io::{IsTerminal, Write},
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
#[cfg(target_os = "linux")]
use roamer_agent::linux::{LinuxBackend, Options};
#[cfg(windows)]
use roamer_agent::windows::{WindowsBackend, account::Account};
use roamer_agent::{backend::Backend, fake::FakeBackend, server::Agent, store::Store};
use roamer_protocol::{
    message::AppId,
    pairing::{MAX_ATTEMPTS, VALID_FOR},
};
use tracing_subscriber::EnvFilter;

/// Lets paired computers run apps on this one.
#[derive(Parser)]
#[command(version)]
struct Arguments {
    /// Where the agent keeps its key, its paired clients and its published apps
    #[arg(long, global = true, value_name = "DIRECTORY")]
    state: Option<PathBuf>,
    /// How to run apps
    #[arg(long, global = true, hide = true, default_value = DEFAULT_BACKEND)]
    backend: BackendKind,
    /// The compositor [default: roamer-compositor beside this program]
    #[cfg(target_os = "linux")]
    #[arg(long, global = true, value_name = "PROGRAM")]
    compositor: Option<PathBuf>,
    /// Which GPU sessions use: auto, none, or the path of a render node
    #[cfg(target_os = "linux")]
    #[arg(long, global = true, default_value = "auto")]
    gpu: String,
    /// The most frames per second that a window can show
    #[cfg(target_os = "linux")]
    #[arg(long, global = true, value_name = "NUMBER", default_value_t = 60)]
    #[arg(value_parser = clap::value_parser!(u32).range(1..=1000))]
    max_fps: u32,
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

fn main() -> Result<()> {
    let arguments = Arguments::parse();
    let state = state_directory(arguments.state.clone())?;
    // First of all, because Windows gives a service little time to report.
    #[cfg(windows)]
    if let Command::Service { listen } = arguments.command {
        return run_service(arguments, state, listen);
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
    tokio::runtime::Runtime::new()?.block_on(run(arguments.command, store, backend))
}

fn make_backend(arguments: &Arguments, #[allow(unused)] store: &Store) -> Result<Arc<dyn Backend>> {
    Ok(match arguments.backend {
        BackendKind::Fake => Arc::new(FakeBackend::new(&[("fake.editor", "Fake Editor")])),
        #[cfg(target_os = "linux")]
        BackendKind::Linux => Arc::new(LinuxBackend::new(Options {
            compositor: match &arguments.compositor {
                Some(program) => program.clone(),
                None => std::env::current_exe()
                    .context("could not find this program's directory. Use --compositor")?
                    .with_file_name("roamer-compositor"),
            },
            gpu: arguments.gpu.clone(),
            max_fps: arguments.max_fps,
            scale_percent: arguments.scale,
        })),
        #[cfg(windows)]
        BackendKind::Windows => Arc::new(WindowsBackend::new(store.clone())),
    })
}

async fn run(command: Command, store: Store, backend: Arc<dyn Backend>) -> Result<()> {
    match command {
        Command::Serve { listen } => serve(store, backend, listen, stop_signal()).await,
        #[cfg(windows)]
        Command::Service { .. } => unreachable!("main has handled this one"),
        #[cfg(windows)]
        Command::Account { account } => choose_account(&store, account),
        Command::Apps => apps(&store, backend.as_ref()).await,
        Command::Publish { apps } => publish(&store, backend.as_ref(), apps).await,
        Command::Unpublish { apps } => unpublish(&store, backend.as_ref(), &apps).await,
        Command::Pair => pair(&store),
        Command::Clients => clients(&store),
        Command::Unpair { fingerprint } => unpair(&store, &fingerprint),
    }
}

fn state_directory(chosen: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(chosen) = chosen {
        return Ok(chosen);
    }
    // The service and the commands run as different users, so they need one place.
    // Only administrators can write here, so nobody else can prepare it.
    #[cfg(windows)]
    if let Some(programs) = std::env::var_os("ProgramFiles") {
        return Ok(PathBuf::from(programs).join("Roamer").join("state"));
    }
    let directories = directories::ProjectDirs::from("", "", "roamer")
        .context("could not find your home directory. Use --state")?;
    let state = directories.state_dir();
    Ok(state.unwrap_or(directories.data_local_dir()).join("agent"))
}

/// Has to come before the first file, because one is the agent's private key.
#[cfg(windows)]
fn prepare(state: &Path, chosen_by_user: bool) -> Result<()> {
    let hint = "Open the terminal as administrator";
    // Someone who tries the agent in a directory of their own has to get in again.
    let user = Account::current().filter(|_| chosen_by_user);
    std::fs::create_dir_all(state)
        .and_then(|()| roamer_agent::windows::system::restrict(state, user.as_ref()))
        .with_context(|| format!("could not make {} private. {hint}", state.display()))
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
    roamer_agent::windows::service::run(work)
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

async fn serve(
    store: Store,
    backend: Arc<dyn Backend>,
    listen: SocketAddr,
    stop: impl Future<Output = Result<()>>,
) -> Result<()> {
    #[cfg(windows)]
    roamer_agent::windows::check_settings();
    #[cfg(target_os = "linux")]
    if rustix::process::geteuid().is_root() {
        bail!("do not run the agent as root. Apps would run as root too");
    }
    let agent = Agent::bind(store, backend, listen, host_name())?;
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

fn host_name() -> String {
    let file = std::fs::read_to_string("/etc/hostname").ok();
    let name = file.or_else(|| std::env::var("COMPUTERNAME").ok());
    let name = name.map(|name| name.trim().to_owned());
    name.filter(|name| !name.is_empty())
        .unwrap_or_else(|| "host".to_owned())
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
    println!("\n* means published. Publish an app with: roamer-agent publish APP");
    Ok(())
}

async fn publish(store: &Store, backend: &dyn Backend, apps: Vec<AppId>) -> Result<()> {
    let installed = backend.apps().await?;
    if let Some(missing) = apps
        .iter()
        .find(|id| installed.iter().all(|app| app.id != **id))
    {
        bail!("there is no app \"{missing}\". List them with: roamer-agent apps");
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
        println!("No client is paired. Pair one with: roamer-agent pair");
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
