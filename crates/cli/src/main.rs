//! The `roamer` command.

use std::{
    ffi::OsString,
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
};

mod agent;
mod background;

use anyhow::{Context, Result, bail};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum, error::ErrorKind};
use roamer_core::{
    client::{
        Client, ClientError,
        hosts::{Host, Hosts, with_port},
        logins::{Login, SavedLogin},
        viewer::{Backend, ViewError, ready, show, viewers},
    },
    state::Side,
};
use roamer_protocol::{
    computer_name,
    message::{AppId, Refusal, Session, SessionId},
    pairing::Code,
};
use tracing_subscriber::EnvFilter;

/// Runs apps on another computer and shows their windows here.
#[derive(Parser)]
#[command(name = "roamer", version)]
struct Arguments {
    /// Where the client keeps its key and its paired hosts
    #[arg(long, global = true, value_name = "DIRECTORY")]
    state: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Pair with a host. Get a code there first, with: roamer agent pair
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
    /// roamer agent unpair
    Forget { host: String },
    /// Save the user name and password for a Windows host in the system's keychain
    Login { host: String },
    /// List the apps that a host has published
    Apps { host: String },
    /// Show or choose what draws the windows of a host's apps
    Backend {
        host: String,
        backend: Option<Choice>,
    },
    /// Start an app and show its windows here
    Launch {
        host: String,
        app: AppId,
        /// Do not ask before taking over from someone who is signed in on the host
        #[arg(long)]
        take_over: bool,
        /// What draws the windows [default: what "roamer backend" says]
        #[arg(long)]
        backend: Option<Choice>,
        /// Return once the app is shown. It stays open without this terminal
        #[arg(short, long)]
        background: bool,
    },
    /// Add an app to the menu of your desktop, or remove it from there
    Shortcut {
        host: String,
        app: AppId,
        /// Remove it. The app and its host stay as they are
        #[arg(long)]
        remove: bool,
    },
    /// List the running sessions on a host
    Sessions { host: String },
    /// Show a running session again
    Connect {
        host: String,
        session: SessionId,
        /// What draws the windows [default: what "roamer backend" says]
        #[arg(long)]
        backend: Option<Choice>,
        /// Return once the app is shown. It stays open without this terminal
        #[arg(short, long)]
        background: bool,
    },
    /// What --background starts
    #[command(hide = true)]
    ShowDetached {
        host: String,
        session: SessionId,
        backend: Choice,
    },
    /// End a session and its app. Unsaved work is lost
    Close {
        host: String,
        session: SessionId,
        /// Do not ask
        #[arg(long)]
        yes: bool,
    },
    /// Install Roamer for your account. Says first what it changes
    Setup {
        /// Undo it. The paired hosts stay
        #[arg(long)]
        undo: bool,
        /// Do not ask
        #[arg(long)]
        yes: bool,
    },
    /// Install FreeRDP, which draws the windows
    #[cfg(windows)]
    InstallFreerdp,
    #[command(version, display_name = "roamer agent")]
    Agent(agent::Arguments),
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Choice {
    /// Roamer's own viewer where it works, and FreeRDP everywhere else
    Auto,
    /// Roamer's own viewer. On Linux it needs a Wayland desktop, and a Windows host has to
    /// allow it
    Stream,
    /// FreeRDP
    Rdp,
}

impl Choice {
    fn backend(self) -> Option<Backend> {
        match self {
            Self::Auto => None,
            Self::Stream => Some(Backend::Stream),
            Self::Rdp => Some(Backend::Rdp),
        }
    }
}

impl From<Option<Backend>> for Choice {
    fn from(backend: Option<Backend>) -> Self {
        match backend {
            None => Self::Auto,
            Some(Backend::Stream) => Self::Stream,
            Some(Backend::Rdp) => Self::Rdp,
        }
    }
}

/// How to show a session.
struct Way<'a> {
    backend: Option<Choice>,
    /// Where the client keeps its state, if another process should show it.
    background: Option<&'a Path>,
}

fn main() -> Result<()> {
    let arguments = parse(std::env::args_os()).unwrap_or_else(|error| error.exit());
    if let Command::Agent(arguments) = arguments.command {
        return agent::main(arguments);
    }
    let runtime = tokio::runtime::Runtime::new()?;
    let result = runtime.block_on(run(arguments));
    // On Windows, reading the output of another program can block a thread for as
    // long as that runs. Dropping the runtime would wait for it.
    runtime.shutdown_background();
    result
}

fn parse(line: impl IntoIterator<Item = OsString>) -> Result<Arguments, clap::Error> {
    let arguments = Arguments::try_parse_from(line)?;
    // Each side has a key of its own, so they must not share a directory by accident.
    if arguments.state.is_some() && matches!(arguments.command, Command::Agent(_)) {
        let text = "--state before agent is the directory of the client, which the agent does not \
                    use. Its own comes after that word: roamer agent --state DIRECTORY";
        return Err(Arguments::command().error(ErrorKind::ArgumentConflict, text));
    }
    Ok(arguments)
}

/// Where a side of Roamer keeps its files, or wherever the user wants it to.
fn directory(chosen: Option<PathBuf>, side: Side) -> Result<PathBuf> {
    let directory = chosen.or_else(|| side.directory());
    directory.context("could not find your home directory. Use --state")
}

async fn run(arguments: Arguments) -> Result<()> {
    let log = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt()
        .with_env_filter(log)
        .with_writer(std::io::stderr)
        // It would panic in the background, where nobody reads the log.
        .log_internal_errors(false)
        .init();
    let state = directory(arguments.state, Side::Client)?;
    let hosts = Hosts::open(&state)?;
    match arguments.command {
        Command::Pair { address, name } => pair(&hosts, &address, name).await,
        Command::Hosts => list_hosts(&hosts),
        Command::Forget { host } => forget(&hosts, &host).await,
        Command::Login { host } => login(&hosts, &host).await,
        Command::Apps { host } => apps(&hosts, &host).await,
        Command::Backend { host, backend } => choose_backend(&hosts, &host, backend),
        Command::Launch {
            host,
            app,
            take_over,
            backend,
            background,
        } => {
            let background = background.then_some(state.as_path());
            let way = Way {
                backend,
                background,
            };
            launch(&hosts, &host, app, take_over, way).await
        }
        Command::Shortcut { host, app, remove } => shortcut(&hosts, &host, &app, remove).await,
        Command::Sessions { host } => sessions(&hosts, &host).await,
        Command::Connect {
            host,
            session,
            backend,
            background,
        } => {
            let background = background.then_some(state.as_path());
            let way = Way {
                backend,
                background,
            };
            connect(&hosts, &host, &session, way).await
        }
        Command::ShowDetached {
            host,
            session,
            backend,
        } => background::show_detached(&hosts, &host, &session, backend).await,
        Command::Close { host, session, yes } => close(&hosts, &host, session, yes).await,
        Command::Setup { undo, yes } => set_up(undo, yes),
        #[cfg(windows)]
        Command::InstallFreerdp => install_freerdp().await,
        Command::Agent(_) => unreachable!("main has handled this one"),
    }
}

fn find(hosts: &Hosts, name: &str) -> Result<Host> {
    hosts.get(name)?.with_context(|| {
        format!("no paired host is called \"{name}\". List them with: roamer hosts")
    })
}

async fn open(hosts: &Hosts, name: &str) -> Result<Client> {
    let host = find(hosts, name)?;
    Ok(Client::connect(&hosts.identity()?, &host.address, host.fingerprint).await?)
}

async fn pair(hosts: &Hosts, address: &str, name: Option<String>) -> Result<()> {
    let address = with_port(address);
    // Never an argument: other users can read those, and the shell saves them.
    let code = Code::parse(&ask("Pairing code: ")?)?;
    let identity = hosts.identity()?;
    let client_name = computer_name().unwrap_or_default();
    let (fingerprint, paired) = Client::pair(&identity, &address, code, client_name).await?;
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
        backend: None,
    };
    hosts.save(&name, host)?;
    println!("Paired. See its apps with: roamer apps {name}");
    Ok(())
}

fn set_up(undo: bool, yes: bool) -> Result<()> {
    if undo {
        println!(
            "This removes Roamer from your account, and the apps of other computers from the menu \
             of your desktop. Open windows stay until you close them."
        );
    } else {
        println!("What Roamer needs to show the apps of other computers here:\n");
        for step in roamer_setup::steps()? {
            println!("{step}");
        }
    }
    if !yes && !confirm("Go on? [y/N] ")? {
        bail!("nothing has changed");
    }
    if undo {
        roamer_setup::undo()?;
        println!("Done. The paired hosts are still known. Each goes with: roamer forget HOST");
    } else {
        roamer_setup::set_up()?;
        println!("Done. Open a new terminal, and pair with a host: roamer pair ADDRESS");
    }
    Ok(())
}

fn list_hosts(hosts: &Hosts) -> Result<()> {
    let all = hosts.all()?;
    if all.is_empty() {
        println!("No host is paired. Pair one with: roamer pair ADDRESS");
    }
    for (name, host) in all {
        println!("{name:<20} {}", host.address);
    }
    Ok(())
}

fn choose_backend(hosts: &Hosts, name: &str, choice: Option<Choice>) -> Result<()> {
    let mut host = find(hosts, name)?;
    if let Some(choice) = choice {
        host.backend = choice.backend();
        hosts.save(name, host.clone())?;
    }
    let choice = Choice::from(host.backend).to_possible_value();
    let choice = choice.expect("no choice is hidden");
    let help = choice.get_help().map(ToString::to_string);
    println!("{}: {}", choice.get_name(), help.unwrap_or_default());
    Ok(())
}

async fn login(hosts: &Hosts, name: &str) -> Result<()> {
    let saved = SavedLogin::of(find(hosts, name)?.fingerprint);
    let before = saved.load().await?.map(|login| login.user);
    save_login(saved, name, before).await
}

async fn save_login(saved: SavedLogin, host: &str, account: Option<String>) -> Result<()> {
    if !std::io::stdin().is_terminal() {
        bail!("{host} needs a password, and there is no terminal to ask on");
    }
    let suggested = account.as_ref().map(|account| format!(" [{account}]"));
    let suggested = suggested.unwrap_or_default();
    let typed = ask(&format!("User name on {host}{suggested}: "))?;
    let user = Some(typed).filter(|typed| !typed.is_empty()).or(account);
    let login = Login {
        user: user.context("there is no user name")?,
        password: rpassword::prompt_password("Password (not the PIN): ")?,
    };
    saved.save(&login).await?;
    println!("Saved in the system's keychain.");
    Ok(())
}

async fn forget(hosts: &Hosts, name: &str) -> Result<()> {
    let login = SavedLogin::of(find(hosts, name)?.fingerprint);
    hosts.forget(name)?;
    // Most hosts have no login, and not every system has a keychain.
    if let Err(error) = login.delete().await {
        tracing::debug!(%error, "no login was deleted");
    }
    println!("Forgot {name}. It still trusts this computer until you run there:");
    println!("  roamer agent unpair {}", hosts.identity()?.fingerprint());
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

async fn launch(
    hosts: &Hosts,
    host: &str,
    app: AppId,
    take_over: bool,
    way: Way<'_>,
) -> Result<()> {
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
    view(hosts, client, host, &session, way).await
}

async fn shortcut(hosts: &Hosts, host: &str, app: &AppId, remove: bool) -> Result<()> {
    let shortcuts = hosts.shortcuts()?;
    let shortcuts =
        shortcuts.context("the menu knows only the usual directory. Leave out --state")?;
    if remove {
        // Also without the host, which may be gone.
        shortcuts.remove(host, app.as_str())?;
        println!("{app} of {host} is not in your menu any more.");
        return Ok(());
    }
    let client = open(hosts, host).await?;
    let apps = client.apps().await?;
    client.disconnect().await;
    let known = apps.into_iter().find(|known| known.id == *app);
    let name = known
        .ok_or_else(|| Refusal::UnknownApp { app: app.clone() })?
        .name;
    shortcuts.add(host, app.as_str(), &name)?;
    println!("Added {name} to the menu of your desktop. The same with --remove takes it away.");
    Ok(())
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

async fn connect(hosts: &Hosts, host: &str, id: &SessionId, way: Way<'_>) -> Result<()> {
    let client = open(hosts, host).await?;
    let session = find_session(&client, host, id).await?;
    view(hosts, client, host, &session, way).await
}

async fn find_session(client: &Client, host: &str, id: &SessionId) -> Result<Session> {
    let sessions = client.sessions().await?;
    let session = sessions.into_iter().find(|session| session.id == *id);
    session.with_context(|| format!("{host} has no session \"{id}\""))
}

fn login_refused(host: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "{host} refused the user name or the password. Change them with: roamer login {host}"
    )
}

/// Shows a session until the user leaves it.
async fn view(
    hosts: &Hosts,
    client: Client,
    host: &str,
    session: &Session,
    way: Way<'_>,
) -> Result<()> {
    println!("{} runs in session {}", session.app.name, session.id);
    let known = find(hosts, host)?;
    let fingerprint = known.fingerprint;
    let choice = way.backend.unwrap_or_else(|| known.backend.into());
    let viewers = viewers(fingerprint, choice.backend());
    // Ctrl+C also reaches FreeRDP. If that ends first, Windows would end this program as well,
    // before it says that the app keeps running, unless something still listens.
    #[cfg(windows)]
    let _listening = tokio::signal::windows::ctrl_c()?;
    let shown = loop {
        let showing = async {
            match way.background {
                Some(_) => ready(session, &viewers).await,
                None => show(&client, session, &viewers, || ()).await,
            }
        };
        let shown = tokio::select! {
            shown = showing => shown,
            // Ctrl+C only disconnects.
            result = tokio::signal::ctrl_c() => { result?; Ok(()) }
        };
        match shown {
            Err(ViewError::LoginNeeded { account }) => {
                save_login(SavedLogin::of(fingerprint), host, Some(account)).await?;
            }
            #[cfg(windows)]
            Err(ViewError::NotInstalled) => {
                let question = "FreeRDP draws the windows, and this version of Roamer needs it. \
                                Download it from msys2.org, about 180 MB? [y/N] ";
                if !std::io::stdin().is_terminal() || !confirm(question)? {
                    bail!(
                        "FreeRDP is not installed. Install it and show the app with:\n  \
                         roamer install-freerdp\n  roamer connect {host} {}",
                        session.id
                    );
                }
                install_freerdp().await?;
            }
            // Not asked again here. Windows locks an account after a few wrong ones.
            Err(ViewError::LoginRefused) => return Err(login_refused(host)),
            shown => break shown,
        }
    };
    if let (Some(state), Ok(())) = (way.background, &shown) {
        client.disconnect().await;
        return background::start(state, host, session, choice).await;
    }
    // The app may have ended, or this may only be a disconnect.
    let (app, id) = (&session.app.name, &session.id);
    let Ok(running) = client.sessions().await else {
        bail!(
            "lost the connection to {host}. {app} was not closed. \
             To show it again: roamer connect {host} {id}"
        );
    };
    client.disconnect().await;
    if !running.iter().any(|other| other.id == *id) {
        println!("{app} has ended.");
        return Ok(());
    }
    say_disconnected(host, session);
    Ok(shown?)
}

fn say_disconnected(host: &str, session: &Session) {
    let (app, id) = (&session.app.name, &session.id);
    println!("Disconnected. {app} keeps running on {host}.");
    println!("  Show it again:  roamer connect {host} {id}");
    println!("  End it:         roamer close {host} {id}");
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

#[cfg(windows)]
async fn install_freerdp() -> Result<()> {
    use roamer_core::client::freerdp::install;

    let installed = install(|finished, all| {
        print!("\rDownloading FreeRDP: {finished} of {all} packages");
        // Only the display of the progress would be late.
        let _ = std::io::stdout().flush();
    });
    let installed = tokio::select! {
        installed = installed => installed.map_err(Into::into),
        result = tokio::signal::ctrl_c() => {
            result?;
            Err(anyhow::anyhow!("FreeRDP was not installed"))
        }
    };
    println!();
    installed?;
    println!("Installed FreeRDP.");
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

#[cfg(test)]
mod tests {
    use super::*;

    fn read(line: &str) -> Result<Arguments, clap::Error> {
        parse(line.split(' ').map(OsString::from))
    }

    #[test]
    fn each_side_says_its_name() {
        for (line, name) in [
            ("roamer --version", "roamer 0"),
            ("roamer agent --version", "roamer agent 0"),
        ] {
            assert!(read(line).err().unwrap().to_string().starts_with(name));
        }
    }

    #[test]
    fn the_client_and_the_agent_never_get_the_directory_of_the_other() {
        for line in ["roamer --state DIR hosts", "roamer hosts --state DIR"] {
            assert_eq!(read(line).unwrap().state.unwrap(), Path::new("DIR"));
        }
        for line in [
            "roamer agent --state DIR clients",
            "roamer agent clients --state DIR",
        ] {
            let arguments = read(line).unwrap();
            assert_eq!(arguments.state, None);
            let Command::Agent(agent) = arguments.command else {
                panic!("{line} is for the agent");
            };
            assert_eq!(agent.state.unwrap(), Path::new("DIR"));
        }
        for line in [
            "roamer --state DIR agent clients",
            "roamer --state DIR agent --state OWN clients",
            "roamer --state DIR agent clients --state OWN",
        ] {
            let refused = read(line).err().expect(line);
            assert_eq!(refused.kind(), ErrorKind::ArgumentConflict);
        }
    }
}
