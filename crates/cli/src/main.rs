//! The `remote-app` command.

use std::{
    io::{IsTerminal, Write},
    path::PathBuf,
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use ras_client_core::{
    Client, ClientError,
    hosts::{Host, Hosts, with_port},
    viewer::{Viewer, show},
    xfreerdp::XFreeRdp,
};
use ras_protocol::{
    message::{AppId, Refusal, Session, SessionId},
    pairing::Code,
};
use tracing_subscriber::EnvFilter;

/// Runs apps on another computer and shows their windows here.
#[derive(Parser)]
#[command(version)]
struct Arguments {
    /// Where the client keeps its key and its paired hosts
    #[arg(long, global = true, value_name = "DIRECTORY")]
    state: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Pair with a host. Get a code there first, with: remote-app-agent pair
    Pair {
        /// The host's name or IP address, with a port if it is not 47600
        address: String,
        /// What to call the host here [default: the name it has given itself]
        #[arg(long)]
        name: Option<String>,
    },
    /// List the paired hosts
    Hosts,
    /// Forget a host. To also remove this client there, run on the host:
    /// remote-app-agent unpair
    Forget { host: String },
    /// List the apps that a host has published
    Apps { host: String },
    /// Start an app and show its windows here
    Launch {
        host: String,
        app: AppId,
        /// Do not ask before taking over from someone who is signed in on the host
        #[arg(long)]
        take_over: bool,
    },
    /// List the running sessions on a host
    Sessions { host: String },
    /// Show a running session again
    Connect { host: String, session: SessionId },
    /// End a session and its app. Unsaved work is lost
    Close {
        host: String,
        session: SessionId,
        /// Do not ask
        #[arg(long)]
        yes: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let arguments = Arguments::parse();
    let log = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt()
        .with_env_filter(log)
        .with_writer(std::io::stderr)
        .init();
    let hosts = Hosts::open(&state_directory(arguments.state)?)?;
    match arguments.command {
        Command::Pair { address, name } => pair(&hosts, &address, name).await,
        Command::Hosts => list_hosts(&hosts),
        Command::Forget { host } => forget(&hosts, &host),
        Command::Apps { host } => apps(&hosts, &host).await,
        Command::Launch {
            host,
            app,
            take_over,
        } => launch(&hosts, &host, app, take_over).await,
        Command::Sessions { host } => sessions(&hosts, &host).await,
        Command::Connect { host, session } => connect(&hosts, &host, &session).await,
        Command::Close { host, session, yes } => close(&hosts, &host, session, yes).await,
    }
}

fn state_directory(chosen: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(chosen) = chosen {
        return Ok(chosen);
    }
    let directories = directories::ProjectDirs::from("", "", "remote-app-suite")
        .context("could not find your home directory. Use --state")?;
    let state = directories.state_dir();
    Ok(state.unwrap_or(directories.data_local_dir()).join("client"))
}

fn viewers() -> Vec<Box<dyn Viewer>> {
    vec![Box::new(XFreeRdp)]
}

async fn open(hosts: &Hosts, name: &str) -> Result<Client> {
    let host = hosts.get(name)?.with_context(|| {
        format!("no paired host is called \"{name}\". List them with: remote-app hosts")
    })?;
    Ok(Client::connect(&hosts.identity()?, &host.address, host.fingerprint).await?)
}

async fn pair(hosts: &Hosts, address: &str, name: Option<String>) -> Result<()> {
    let address = with_port(address);
    // Never an argument: other users can read those, and the shell saves them.
    let code = Code::parse(&ask("Pairing code: ")?)?;
    let identity = hosts.identity()?;
    let (fingerprint, paired) = Client::pair(&identity, &address, code, this_computer()).await?;
    let name = name.unwrap_or(paired.host_name);
    let replaced = hosts
        .get(&name)?
        .is_some_and(|old| old.fingerprint != fingerprint);
    if replaced {
        println!("This replaces another host that was called \"{name}\".");
    }
    let host = Host {
        address,
        fingerprint,
    };
    hosts.save(&name, host)?;
    println!("Paired. See its apps with: remote-app apps {name}");
    Ok(())
}

fn this_computer() -> String {
    let file = std::fs::read_to_string("/etc/hostname").ok();
    let name = file.or_else(|| std::env::var("COMPUTERNAME").ok());
    name.unwrap_or_default().trim().to_owned()
}

fn list_hosts(hosts: &Hosts) -> Result<()> {
    let all = hosts.all()?;
    if all.is_empty() {
        println!("No host is paired. Pair one with: remote-app pair ADDRESS");
    }
    for (name, host) in all {
        println!("{name:<20} {}", host.address);
    }
    Ok(())
}

fn forget(hosts: &Hosts, name: &str) -> Result<()> {
    if !hosts.forget(name)? {
        bail!("no paired host is called \"{name}\"");
    }
    println!("Forgot {name}. It still trusts this computer until you run there:");
    println!(
        "  remote-app-agent unpair {}",
        hosts.identity()?.fingerprint()
    );
    Ok(())
}

async fn apps(hosts: &Hosts, host: &str) -> Result<()> {
    let client = open(hosts, host).await?;
    let apps = client.apps().await?;
    if apps.is_empty() {
        println!("{host} has not published any app.");
    }
    for app in apps {
        println!("{:<40} {}", app.id, app.name);
    }
    client.disconnect().await;
    Ok(())
}

async fn launch(hosts: &Hosts, host: &str, app: AppId, take_over: bool) -> Result<()> {
    let client = open(hosts, host).await?;
    let session = match client.launch(app.clone(), take_over).await {
        Err(ClientError::Refused(Refusal::HostInUse { user })) => {
            let question = format!(
                "{user} is signed in on {host}. Taking over interrupts them. Take over? [y/N] "
            );
            if !confirm(&question)? {
                bail!("nothing was started");
            }
            client.launch(app, true).await?
        }
        result => result?,
    };
    view(client, host, &session).await
}

async fn sessions(hosts: &Hosts, host: &str) -> Result<()> {
    let client = open(hosts, host).await?;
    let sessions = client.sessions().await?;
    if sessions.is_empty() {
        println!("Nothing is running on {host}.");
    }
    for session in sessions {
        println!("{:<40} {}", session.id, session.app.name);
    }
    client.disconnect().await;
    Ok(())
}

async fn connect(hosts: &Hosts, host: &str, id: &SessionId) -> Result<()> {
    let client = open(hosts, host).await?;
    let sessions = client.sessions().await?;
    let session = sessions.into_iter().find(|session| session.id == *id);
    let session = session.with_context(|| format!("{host} has no session \"{id}\""))?;
    view(client, host, &session).await
}

async fn view(client: Client, host: &str, session: &Session) -> Result<()> {
    println!("{} runs in session {}", session.app.name, session.id);
    let viewers = viewers();
    let viewers: Vec<&dyn Viewer> = viewers.iter().map(Box::as_ref).collect();
    let shown = tokio::select! {
        shown = show(&client, session, &viewers) => shown,
        // Ctrl+C only disconnects.
        result = tokio::signal::ctrl_c() => { result?; Ok(()) }
    };
    // The app may have ended, or this may only be a disconnect.
    let (app, id) = (&session.app.name, &session.id);
    let Ok(running) = client.sessions().await else {
        bail!(
            "lost the connection to {host}. {app} was not closed. \
             To show it again: remote-app connect {host} {id}"
        );
    };
    client.disconnect().await;
    if !running.iter().any(|other| other.id == *id) {
        println!("{app} has ended.");
        return Ok(());
    }
    println!("Disconnected. {app} keeps running on {host}.");
    println!("  Show it again:  remote-app connect {host} {id}");
    println!("  End it:         remote-app close {host} {id}");
    Ok(shown?)
}

async fn close(hosts: &Hosts, host: &str, session: SessionId, yes: bool) -> Result<()> {
    let question = format!("Ending {session} loses unsaved work. End it? [y/N] ");
    if !yes && !confirm(&question)? {
        bail!("nothing was closed");
    }
    let client = open(hosts, host).await?;
    client.close(session.clone(), true).await?;
    println!("Closed {session}.");
    client.disconnect().await;
    Ok(())
}

fn ask(question: &str) -> Result<String> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(answer.trim().to_owned())
}

fn confirm(question: &str) -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        bail!("this needs a yes, and there is no terminal to ask on. See --help");
    }
    let answer = ask(question)?.to_lowercase();
    Ok(answer == "y" || answer == "yes")
}
