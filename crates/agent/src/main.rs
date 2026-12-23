//! The `remote-app-agent` command.

use std::{
    io::{IsTerminal, Write},
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
#[cfg(target_os = "linux")]
use ras_agent::linux::{LinuxBackend, Options};
use ras_agent::{backend::Backend, fake::FakeBackend, server::Agent, store::Store};
use ras_protocol::{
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
    /// The Weston that `weston/build.sh` has built
    #[cfg(target_os = "linux")]
    #[arg(
        long,
        global = true,
        value_name = "PROGRAM",
        default_value = "/opt/weston/bin/weston"
    )]
    weston: PathBuf,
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
} else {
    "fake"
};

#[derive(Clone, Copy, ValueEnum)]
enum BackendKind {
    /// Runs no apps. For trying out the protocol
    Fake,
    #[cfg(target_os = "linux")]
    Linux,
}

#[derive(Subcommand)]
enum Command {
    /// Run the service. It needs no window and no desktop
    Serve {
        /// The address and UDP port to listen on
        #[arg(long, default_value = "[::]:47600")]
        listen: SocketAddr,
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

#[tokio::main]
async fn main() -> Result<()> {
    let arguments = Arguments::parse();
    let log = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(log)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();
    let store = Store::open(&state_directory(arguments.state)?)?;
    let backend: Arc<dyn Backend> = match arguments.backend {
        BackendKind::Fake => Arc::new(FakeBackend::new(&[("fake.editor", "Fake Editor")])),
        #[cfg(target_os = "linux")]
        BackendKind::Linux => Arc::new(LinuxBackend::new(Options {
            weston: arguments.weston,
            scale_percent: arguments.scale,
        })),
    };
    match arguments.command {
        Command::Serve { listen } => serve(store, backend, listen).await,
        Command::Apps => apps(&store, backend.as_ref()).await,
        Command::Publish { apps } => publish(&store, backend.as_ref(), apps).await,
        Command::Unpublish { apps } => unpublish(&store, &apps),
        Command::Pair => pair(&store),
        Command::Clients => clients(&store),
        Command::Unpair { fingerprint } => unpair(&store, &fingerprint),
    }
}

fn state_directory(chosen: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(chosen) = chosen {
        return Ok(chosen);
    }
    let directories = directories::ProjectDirs::from("", "", "remote-app-suite")
        .context("could not find your home directory. Use --state")?;
    let state = directories.state_dir();
    Ok(state.unwrap_or(directories.data_local_dir()).join("agent"))
}

async fn serve(store: Store, backend: Arc<dyn Backend>, listen: SocketAddr) -> Result<()> {
    #[cfg(target_os = "linux")]
    if rustix::process::geteuid().is_root() {
        bail!("do not run the agent as root. Apps would run as root too");
    }
    let agent = Agent::bind(store, backend, listen, host_name())?;
    tracing::info!(address = %agent.address()?, "listening");
    tokio::select! {
        () = agent.run() => {}
        result = stop_signal() => result?,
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
    println!("\n* means published. Publish an app with: remote-app-agent publish APP");
    Ok(())
}

async fn publish(store: &Store, backend: &dyn Backend, apps: Vec<AppId>) -> Result<()> {
    let installed = backend.apps().await?;
    if let Some(missing) = apps
        .iter()
        .find(|id| installed.iter().all(|app| app.id != **id))
    {
        bail!("there is no app \"{missing}\". List them with: remote-app-agent apps");
    }
    for app in apps {
        println!("published {app}");
        store.publish(app)?;
    }
    Ok(())
}

fn unpublish(store: &Store, apps: &[AppId]) -> Result<()> {
    for app in apps {
        if !store.unpublish(app)? {
            bail!("\"{app}\" was not published");
        }
        println!("unpublished {app}");
    }
    Ok(())
}

fn pair(store: &Store) -> Result<()> {
    let code = store.offer_pairing()?;
    let minutes = VALID_FOR.as_secs() / 60;
    println!("Pairing code: {}", code.show());
    println!("It works once, for {minutes} minutes and {MAX_ATTEMPTS} attempts.");
    println!("On the other computer, run: remote-app pair ADDRESS-OF-THIS-COMPUTER");
    std::io::stdout().flush()?;
    Ok(())
}

fn clients(store: &Store) -> Result<()> {
    let clients = store.clients()?;
    if clients.is_empty() {
        println!("No client is paired. Pair one with: remote-app-agent pair");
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
