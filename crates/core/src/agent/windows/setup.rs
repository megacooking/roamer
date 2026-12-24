//! Installs the agent as a service for the whole PC, and undoes that.
//!
//! All of it needs an administrator. The window has no such rights, so it starts
//! `roamer agent setup` with them, and Windows asks the user once.
#![allow(unsafe_code)]

use std::{
    env,
    ffi::OsStr,
    fs, io,
    os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

use roamer_setup::{Programs, State, Step, take_away};
use serde::{Deserialize, Serialize};
use tokio::{
    io::AsyncReadExt,
    net::windows::named_pipe::{NamedPipeServer, ServerOptions},
};
use windows::{
    Win32::{
        Foundation::{ERROR_CANCELLED, HANDLE, WAIT_OBJECT_0},
        Storage::FileSystem::SECURITY_IDENTIFICATION,
        System::{
            Pipes::GetNamedPipeClientProcessId,
            Threading::{GetProcessId, INFINITE, WaitForSingleObject},
        },
        UI::{
            Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
            WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL},
        },
    },
    core::{PCWSTR, w},
};
use windows_service::{
    service::{
        ServiceAccess, ServiceErrorControl, ServiceInfo, ServiceStartType, ServiceState,
        ServiceType,
    },
    service_manager::{ServiceManager, ServiceManagerAccess},
};

use super::{
    account::Account,
    directory, registry, service,
    system::{program_files, system_program},
};
use crate::{agent::store::Store, state::Side};

const DISPLAY_NAME: &str = "Roamer agent";
const NEEDED: [&str; 1] = ["roamer"];
/// Without a window of its own.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const STOP_TIME: Duration = Duration::from_secs(30);
/// What the setup has changed that may also have been so before.
const CHANGED: &str = "setup.json";
/// Beside the programs, where everybody can read it. So the window, which has no rights,
/// can show what is chosen, and doing the setup again keeps it.
const CHOICES: &str = "choices.json";

/// How the owner wants to show apps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choices {
    /// Whose apps they are.
    pub account: Option<Account>,
    /// With Windows' own Remote Desktop, which asks for the Windows password.
    pub remote_desktop: bool,
    /// With Roamer's own viewer, without a password.
    pub stream: bool,
}

impl Choices {
    /// Whether there is at least one way.
    pub fn are_enough(&self) -> bool {
        self.remote_desktop || self.stream
    }
}

impl Default for Choices {
    /// Those of the last time, if there was one.
    fn default() -> Self {
        chosen().unwrap_or_else(|| Self {
            account: Account::current(),
            remote_desktop: registry::has_remote_desktop(),
            stream: false,
        })
    }
}

fn chosen() -> Option<Choices> {
    let file = programs().ok()?.directory().join(CHOICES);
    serde_json::from_slice(&fs::read(file).ok()?).ok()
}

fn note(choices: &Choices) -> io::Result<()> {
    let file = programs()?.directory().join(CHOICES);
    fs::write(file, serde_json::to_vec(choices)?)
}

/// After the owner has chosen something else without the setup.
pub fn note_changes(store: &Store) -> io::Result<()> {
    let Some(old) = chosen() else { return Ok(()) };
    note(&Choices {
        account: store.account().map_err(io::Error::other)?,
        stream: store.streaming().map_err(io::Error::other)?,
        ..old
    })
}

#[derive(Default, Serialize, Deserialize)]
struct Changed {
    remote_desktop: bool,
}

fn programs() -> io::Result<Programs> {
    let folder = program_files()?.join("Roamer");
    let licences = folder.join("licenses");
    Programs::to(folder, licences)
}

// ---- What is there ----

/// What `choices` need. Anybody can look at it.
pub fn steps(choices: &Choices) -> io::Result<Vec<Step>> {
    let programs = programs()?;
    let missing = programs.missing(&NEEDED);
    let account = choices.account.as_ref().map(Account::to_string);
    let (about, state) = if missing.is_empty() {
        let about = format!(
            "Copies the programs to {}, and adds the service {}. It starts with Windows. Only \
             computers that you pair can use it, and only for the apps that you choose. They \
             run as {}.",
            programs.directory().display(),
            service::NAME,
            account.unwrap_or_else(|| "the account that you choose".to_owned()),
        );
        let is_new = programs.are_ready(&NEEDED) && !programs.old_agent().exists();
        let is_done = is_new && service_runs();
        let about = about + programs.about_old_agent();
        (about, if is_done { State::Done } else { State::Open })
    } else {
        let about = "This download lacks roamer. Unpack all of it into one folder.";
        (about.to_owned(), State::Yours(None))
    };
    let mut steps = vec![
        Step {
            name: "Run the agent",
            about,
            state,
        },
        Step {
            name: "Let other computers through the firewall",
            about: "Opens UDP port 47600 for computers in your own network. Nothing else."
                .to_owned(),
            state: if has_rule() { State::Done } else { State::Open },
        },
    ];
    if choices.remote_desktop {
        steps.push(about_remote_desktop());
    }
    Ok(steps)
}

fn about_remote_desktop() -> Step {
    let (about, state) = if !registry::has_remote_desktop() {
        let about = "This edition of Windows does not have it. Only Windows Pro does.";
        (about, State::Yours(None))
    } else {
        let about = "Turns on the switch in Settings > System > Remote Desktop. The other \
                     computer asks for your Windows password, and nobody can work at this PC \
                     while it shows an app.";
        let is_on = registry::remote_desktop_is_on();
        (about, if is_on { State::Done } else { State::Open })
    };
    Step {
        name: "Turn on Remote Desktop",
        about: about.to_owned(),
        state,
    }
}

fn service_runs() -> bool {
    let connect = ServiceManagerAccess::CONNECT;
    let manager = ServiceManager::local_computer(None::<&str>, connect);
    let service =
        manager.and_then(|it| it.open_service(service::NAME, ServiceAccess::QUERY_STATUS));
    let status = service.and_then(|service| service.query_status());
    status.is_ok_and(|status| status.current_state == ServiceState::Running)
}

/// Whether the agent is installed, running or not.
pub fn is_set_up() -> bool {
    let connect = ServiceManagerAccess::CONNECT;
    let manager = ServiceManager::local_computer(None::<&str>, connect);
    let service =
        manager.and_then(|it| it.open_service(service::NAME, ServiceAccess::QUERY_STATUS));
    service.is_ok()
}

// ---- The firewall ----

/// Runs netsh, and returns whether it did what it should.
fn firewall(action: &str, more: &[&str]) -> io::Result<bool> {
    let mut command = Command::new(system_program("netsh.exe")?);
    command
        .args(["advfirewall", "firewall", action, "rule"])
        // As its own documentation quotes it.
        .raw_arg(format!("name=\"{DISPLAY_NAME}\""))
        .args(more)
        .creation_flags(CREATE_NO_WINDOW);
    Ok(command.output()?.status.success())
}

fn has_rule() -> bool {
    firewall("show", &[]).unwrap_or(false)
}

fn open_firewall() -> io::Result<()> {
    if has_rule() {
        return Ok(());
    }
    let rule = [
        "dir=in",
        "action=allow",
        "protocol=UDP",
        "localport=47600",
        "remoteip=localsubnet",
    ];
    match firewall("add", &rule)? {
        true => Ok(()),
        false => Err(io::Error::other(
            "netsh could not add a rule to the firewall",
        )),
    }
}

// ---- The service ----

fn manager() -> io::Result<ServiceManager> {
    let access = ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE;
    ServiceManager::local_computer(None::<&str>, access).map_err(from_windows)
}

fn from_windows(error: windows_service::Error) -> io::Error {
    match error {
        windows_service::Error::Winapi(error) => error,
        other => io::Error::other(other),
    }
}

/// Returns whether there is one.
fn stop_service(manager: &ServiceManager) -> io::Result<bool> {
    let access = ServiceAccess::QUERY_STATUS | ServiceAccess::STOP;
    let Ok(service) = manager.open_service(service::NAME, access) else {
        return Ok(false);
    };
    let state = || {
        let status = service.query_status().map_err(from_windows);
        status.map(|status| status.current_state)
    };
    if state()? != ServiceState::Stopped {
        service.stop().map_err(from_windows)?;
    }
    let until = Instant::now() + STOP_TIME;
    while state()? != ServiceState::Stopped {
        if Instant::now() > until {
            return Err(io::Error::other("the service RoamerAgent does not stop"));
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(true)
}

fn start_service(manager: &ServiceManager, program: &Path) -> io::Result<()> {
    let about = ServiceInfo {
        name: service::NAME.into(),
        display_name: DISPLAY_NAME.into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: program.to_owned(),
        launch_arguments: vec!["agent".into(), "service".into()],
        dependencies: Vec::new(),
        account_name: None,
        account_password: None,
    };
    let access = ServiceAccess::START | ServiceAccess::CHANGE_CONFIG;
    let service = match manager.open_service(service::NAME, access) {
        Ok(service) => {
            service.change_config(&about).map_err(from_windows)?;
            service
        }
        Err(_) => manager
            .create_service(&about, access)
            .map_err(from_windows)?,
    };
    let what = "Lets paired computers use the apps that the owner of this PC has chosen.";
    service.set_description(what).map_err(from_windows)?;
    service.start::<&OsStr>(&[]).map_err(from_windows)
}

// ---- Changes ----

/// Says which part did not work.
fn doing(what: &'static str) -> impl Fn(io::Error) -> io::Error {
    move |error| io::Error::new(error.kind(), format!("could not {what}: {error}"))
}

fn state() -> io::Result<PathBuf> {
    Side::Agent
        .directory()
        .ok_or_else(|| io::Error::other("Windows does not say where programs go"))
}

/// Apps that are shown go on, but the agent forgets that it has started them.
pub fn set_up(choices: &Choices) -> io::Result<()> {
    if !choices.are_enough() {
        let text = "choose at least one way to show apps. This needs Remote Desktop, which \
                    only Windows Pro has, or the permission to show them without a password";
        return Err(io::Error::other(text));
    }
    let programs = programs()?;
    if !programs.missing(&NEEDED).is_empty() {
        let text = "this download lacks roamer. Unpack all of it into one folder";
        return Err(io::Error::other(text));
    }
    let state = state()?;
    directory::prepare(&state, false).map_err(io::Error::other)?;
    let manager = manager().map_err(doing("open the services"))?;
    stop_service(&manager).map_err(doing("stop the service"))?;
    programs.copy()?;
    let store = Store::open(&state).map_err(io::Error::other)?;
    if let Some(account) = &choices.account {
        store
            .set_account(account.clone())
            .map_err(io::Error::other)?;
    }
    store
        .set_streaming(choices.stream)
        .map_err(io::Error::other)?;
    note(choices)?;
    if choices.remote_desktop && !registry::remote_desktop_is_on() {
        let changed = Changed {
            remote_desktop: true,
        };
        let changed = serde_json::to_vec(&changed)?;
        // First, so that an interrupted setup can also be undone.
        fs::write(state.join(CHANGED), changed)?;
        registry::turn_remote_desktop(true)
            .map_err(|error| doing("turn on Remote Desktop")(error.into()))?;
        if !registry::remote_desktop_is_on() {
            let text = "a policy of this PC forbids Remote Desktop";
            return Err(io::Error::other(text));
        }
    }
    open_firewall()?;
    let program = programs.path("roamer");
    start_service(&manager, &program).map_err(doing("start the service"))?;
    // Last, so that an interrupted setup leaves a service that starts.
    take_away(&programs.old_agent()).map_err(doing("remove the old roamer-agent"))
}

/// Forgets the paired computers. The apps that are shown go on.
pub fn undo() -> io::Result<()> {
    let programs = programs()?;
    let manager = manager().map_err(doing("open the services"))?;
    if stop_service(&manager).map_err(doing("stop the service"))? {
        let service = manager.open_service(service::NAME, ServiceAccess::DELETE);
        let deleted = service.and_then(|service| service.delete());
        deleted.map_err(|error| doing("remove the service")(from_windows(error)))?;
    }
    if has_rule() && !firewall("delete", &[])? {
        return Err(io::Error::other(
            "netsh could not remove the rule of the firewall",
        ));
    }
    for launcher in registry::published() {
        registry::unpublish(&launcher.app.id)
            .map_err(|error| doing("remove an app from the registry")(error.into()))?;
    }
    let state = state()?;
    let changed = fs::read(state.join(CHANGED)).unwrap_or_default();
    let changed: Changed = serde_json::from_slice(&changed).unwrap_or_default();
    if changed.remote_desktop {
        registry::turn_remote_desktop(false)
            .map_err(|error| doing("turn off Remote Desktop")(error.into()))?;
    }
    if state.is_dir() {
        fs::remove_dir_all(state).map_err(doing("remove the key of the agent"))?;
    }
    programs.remove()?;
    take_away(&programs.directory().join(CHOICES))?;
    // Not if there is something else in it.
    let _ = fs::remove_dir(programs.directory());
    Ok(())
}

// ---- As administrator ----

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// Windows asks the user first.
fn start_as_administrator(program: &Path, arguments: &str, show: bool) -> io::Result<OwnedHandle> {
    let (file, arguments) = (wide(program.as_os_str()), wide(arguments.as_ref()));
    let mut about = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(arguments.as_ptr()),
        nShow: if show { SW_SHOWNORMAL.0 } else { SW_HIDE.0 },
        ..SHELLEXECUTEINFOW::default()
    };
    // SAFETY: the structure is as large as it says, and the texts live long enough. The
    // handle is new and belongs to us.
    unsafe {
        ShellExecuteExW(&mut about).map_err(|error| {
            if error.code() == ERROR_CANCELLED.to_hresult() {
                io::Error::other("Windows was told not to allow it, so nothing has changed")
            } else {
                error.into()
            }
        })?;
        if about.hProcess.is_invalid() {
            return Err(io::Error::other("Windows did not start it"));
        }
        Ok(OwnedHandle::from_raw_handle(about.hProcess.0))
    }
}

/// Opens the window as administrator, in the folder that only administrators can write
/// to.
pub fn open_window() -> io::Result<()> {
    let window = programs()?.path("roamer-gui");
    if !window.is_file() {
        let text = "Roamer has not been set up on this PC yet";
        return Err(io::Error::other(text));
    }
    start_as_administrator(&window, "--this-computer", true).map(drop)
}

fn pipe_path(name: &str) -> String {
    format!(r"\\.\pipe\{name}")
}

/// Does [`set_up`] as administrator, or [`undo`] without choices.
pub async fn as_administrator(choices: Option<Choices>) -> io::Result<()> {
    let program = env::current_exe()?.with_file_name("roamer.exe");
    if !program.is_file() {
        let text = "this download lacks roamer. Unpack all of it into one folder";
        return Err(io::Error::other(text));
    }
    // The other program has no terminal, so it says here what went wrong.
    let name = format!("roamer-{:032x}", rand::random::<u128>());
    let mut report = ServerOptions::new()
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .max_instances(1)
        .access_outbound(false)
        .create(pipe_path(&name))?;
    let mut arguments = format!("agent setup --yes --report {name}");
    match choices {
        None => arguments += " --undo",
        Some(choices) => {
            if let Some(account) = &choices.account {
                // Windows allows no quotes in it.
                arguments += &format!(" --account \"{account}\"");
            }
            let switch = |on| if on { "on" } else { "off" };
            arguments += &format!(
                " --remote-desktop {} --stream {}",
                switch(choices.remote_desktop),
                switch(choices.stream)
            );
        }
    }
    let start = move || start_as_administrator(&program, &arguments, false);
    let process = tokio::task::spawn_blocking(start).await??;
    let handle = process.as_raw_handle() as isize;
    let ended = tokio::task::spawn_blocking(move || {
        // SAFETY: takes no pointers. The handle is closed only after this.
        unsafe { WaitForSingleObject(HANDLE(handle as _), INFINITE) == WAIT_OBJECT_0 }
    });
    let mut said = std::pin::pin!(read_report(&mut report, &process));
    let said = tokio::select! {
        said = &mut said => said?,
        _ = ended => {
            // What it has said can still be on its way.
            let said = tokio::time::timeout(Duration::from_secs(1), said).await;
            said.unwrap_or_else(|_| Ok("the setup has ended without a word".to_owned()))?
        }
    };
    if said == DONE {
        return Ok(());
    }
    Err(io::Error::other(said))
}

const DONE: &str = "done";

async fn read_report(report: &mut NamedPipeServer, process: &OwnedHandle) -> io::Result<String> {
    report.connect().await?;
    let mut client = 0;
    // SAFETY: the number is written here.
    let is_right = unsafe {
        GetNamedPipeClientProcessId(HANDLE(report.as_raw_handle()), &mut client)?;
        client == GetProcessId(HANDLE(process.as_raw_handle()))
    };
    if !is_right {
        return Err(io::Error::other("another program has answered"));
    }
    let mut said = String::new();
    match report.read_to_string(&mut said).await {
        // This is how a pipe ends in Windows.
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Err(error),
        _ => Ok(said),
    }
}

/// Tells [`as_administrator`] how it went.
pub fn report(name: &str, result: &io::Result<()>) -> io::Result<()> {
    use io::Write;

    let said = match result {
        Ok(()) => DONE.to_owned(),
        Err(error) => error.to_string(),
    };
    // Whoever has the pipe must not act with the rights of an administrator.
    let mut pipe = fs::OpenOptions::new()
        .write(true)
        .security_qos_flags(SECURITY_IDENTIFICATION.0)
        .open(pipe_path(name))?;
    pipe.write_all(said.as_bytes())
}
