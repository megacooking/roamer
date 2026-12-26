//! Starts programs in the session of the user who is signed in, and talks to one of them.
#![allow(unsafe_code)]

use std::{
    env,
    ffi::OsStr,
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
    process::ExitStatus,
    ptr::{null, null_mut},
    time::Duration,
};

use tokio::{
    net::windows::named_pipe::{NamedPipeServer, PipeMode, ServerOptions},
    time::timeout,
};
use windows::{
    Win32::{
        Foundation::{
            ERROR_ELEVATION_REQUIRED, ERROR_PRIVILEGE_NOT_HELD, HANDLE, HLOCAL, LocalFree,
        },
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                SDDL_REVISION_1,
            },
            GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
            TOKEN_USER, TokenUser,
        },
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
                JobObjectBasicAccountingInformation, OpenJobObjectW, QueryInformationJobObject,
                TerminateJobObject,
            },
            Pipes::GetNamedPipeClientProcessId,
            RemoteDesktop::{ProcessIdToSessionId, WTSQueryUserToken},
            Threading::{
                CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
                CreateProcessAsUserW, CreateProcessW, GetCurrentProcess, GetExitCodeProcess,
                OpenProcessToken, PROCESS_INFORMATION, ResumeThread, STARTUPINFOW,
                TerminateProcess,
            },
        },
    },
    core::{HSTRING, PCWSTR, PWSTR},
};

/// `JOB_OBJECT_QUERY`, which the metadata of Windows' API lacks.
const JOB_OBJECT_QUERY: u32 = 4;
/// How long a program may take to open its pipes.
const START_TIME: Duration = Duration::from_secs(20);

/// Nobody can guess it.
fn random_name() -> String {
    format!("roamer-{:032x}", rand::random::<u128>())
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

// ---- The user ----

/// The user who is signed in to a session.
pub struct User {
    /// Nothing if this program runs as that user itself.
    token: Option<OwnedHandle>,
    /// The number that Windows has for the account.
    sid: String,
}

impl User {
    pub fn of(session: u32) -> io::Result<Self> {
        let token = token_of(session)?;
        let sid = match &token {
            Some(token) => sid_of(token)?,
            None => sid_of(&own_token()?)?,
        };
        Ok(Self { token, sid })
    }

    /// Lets the system and this user in, and nobody else. `rights` are those of the user.
    fn only(&self, rights: &str) -> io::Result<Descriptor> {
        // The owner is who runs this program, which is the system for a service.
        let list = format!("D:P(A;;GA;;;SY)(A;;GA;;;OW)(A;;{rights};;;{})", self.sid);
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the text lives long enough, and `Descriptor` frees what this makes.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(list),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }?;
        Ok(Descriptor(descriptor))
    }
}

struct Descriptor(PSECURITY_DESCRIPTOR);

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: Windows made it with this allocator.
        unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

impl Descriptor {
    /// Valid as long as `self`.
    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: false.into(),
        }
    }
}

/// Only the system may ask for the token of another session.
fn token_of(session: u32) -> io::Result<Option<OwnedHandle>> {
    let mut token = HANDLE::default();
    // SAFETY: the handle is written here, and then belongs to us.
    match unsafe { WTSQueryUserToken(session, &mut token) } {
        Ok(()) => Ok(Some(unsafe { OwnedHandle::from_raw_handle(token.0) })),
        Err(error) if error.code() == ERROR_PRIVILEGE_NOT_HELD.to_hresult() => {
            let mut own = 0;
            // SAFETY: the number is written here.
            unsafe { ProcessIdToSessionId(std::process::id(), &mut own) }?;
            let text = "the agent has to run as a service, or in the session of the user";
            (own == session)
                .then_some(None)
                .ok_or(io::Error::other(text))
        }
        Err(error) => Err(error.into()),
    }
}

fn own_token() -> io::Result<OwnedHandle> {
    let mut token = HANDLE::default();
    // SAFETY: the handle is written here, and then belongs to us.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        Ok(OwnedHandle::from_raw_handle(token.0))
    }
}

fn sid_of(token: &OwnedHandle) -> io::Result<String> {
    // It is a structure with numbers behind it, so the place has to fit for both.
    let mut data = [0_u64; 64];
    let mut length = 0;
    let mut text = PWSTR::null();
    // SAFETY: the buffer is as large as it says. The text is freed after it was copied.
    unsafe {
        GetTokenInformation(
            HANDLE(token.as_raw_handle()),
            TokenUser,
            Some(data.as_mut_ptr().cast()),
            size_of_val(&data) as u32,
            &mut length,
        )?;
        let user = &*data.as_ptr().cast::<TOKEN_USER>();
        ConvertSidToStringSidW(user.User.Sid, &mut text)?;
        let sid = String::from_utf16_lossy(text.as_wide());
        LocalFree(Some(HLOCAL(text.0.cast())));
        Ok(sid)
    }
}

// ---- Programs ----

/// A running program. Dropping this leaves it alone.
pub struct Process {
    handle: OwnedHandle,
    id: u32,
}

impl Process {
    pub fn end(&self) {
        // SAFETY: takes no pointers. It fails if the program has ended.
        let _ = unsafe { TerminateProcess(HANDLE(self.handle.as_raw_handle()), 1) };
    }

    pub fn runs(&self) -> bool {
        self.status().is_none()
    }

    /// How it has ended, if it has.
    fn status(&self) -> Option<ExitStatus> {
        const STILL_ACTIVE: u32 = 259;
        let mut code = 0;
        // SAFETY: the number is written here.
        unsafe { GetExitCodeProcess(HANDLE(self.handle.as_raw_handle()), &mut code) }.ok()?;
        (code != STILL_ACTIVE).then(|| ExitStatus::from_raw(code))
    }
}

/// What to start. `arguments` are as in a command line.
pub struct Program<'a> {
    pub path: &'a Path,
    pub arguments: &'a str,
    /// It and all that it starts belong to this.
    pub job: Option<&'a Job>,
    /// The user wants to see it. So one for the console gets a window.
    pub is_app: bool,
}

/// What Windows shows a console with. If a program starts by itself, Windows 11 gives it to
/// Windows Terminal instead. That runs outside of the job, so nobody would see its window.
fn console() -> io::Result<PathBuf> {
    let windows = env::var_os("SystemRoot").ok_or(io::ErrorKind::NotFound)?;
    Ok(Path::new(&windows).join(r"System32\conhost.exe"))
}

/// Whether a program is one for the console. Its file says so, see "PE Format" in Microsoft's
/// documentation.
fn is_for_console(path: &Path) -> io::Result<bool> {
    const START_OF_HEADERS: u64 = 0x3C;
    /// After the signature, the first header and the start of the second one.
    const SUBSYSTEM: u64 = 4 + 20 + 68;
    const CONSOLE: u16 = 3;
    let mut file = File::open(path)?;
    let mut start = [0; 4];
    file.seek(SeekFrom::Start(START_OF_HEADERS))?;
    file.read_exact(&mut start)?;
    let mut subsystem = [0; 2];
    file.seek(SeekFrom::Start(
        u64::from(u32::from_le_bytes(start)) + SUBSYSTEM,
    ))?;
    file.read_exact(&mut subsystem)?;
    Ok(u16::from_le_bytes(subsystem) == CONSOLE)
}

/// Starts a program on the user's desktop, with the rights and the environment that it
/// has when the user starts it.
pub fn start(user: &User, program: &Program) -> io::Result<Process> {
    let path = program.path;
    let mut command = format!("\"{}\" {}", path.display(), program.arguments);
    let directory = path.parent().map(wide);
    let directory = PCWSTR(directory.as_ref().map_or(null(), |it| it.as_ptr()));
    // If the file cannot be read, Windows says why it does not start.
    let path = if program.is_app && is_for_console(path).unwrap_or_default() {
        let console = console()?;
        command = format!("\"{}\" {command}", console.display());
        wide(console)
    } else {
        wide(path)
    };
    let mut command = wide(command.trim_end());
    let mut desktop = wide(r"winsta0\default");
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop.as_mut_ptr()),
        ..STARTUPINFOW::default()
    };
    // It must not run before it is in the job, or it could start others outside of it.
    let flags = CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW | CREATE_SUSPENDED;
    let mut started = PROCESS_INFORMATION::default();
    let (path, text) = (PCWSTR(path.as_ptr()), Some(PWSTR(command.as_mut_ptr())));
    // SAFETY: all texts end with a zero and live long enough, and the structures are as
    // large as they say. No handle is inherited. The new handles belong to us.
    let done = unsafe {
        match &user.token {
            None => CreateProcessW(
                path,
                text,
                None,
                None,
                false,
                flags,
                None,
                directory,
                &startup,
                &mut started,
            ),
            Some(token) => {
                let token = Some(HANDLE(token.as_raw_handle()));
                let mut environment = null_mut();
                CreateEnvironmentBlock(&mut environment, token, false)?;
                let done = CreateProcessAsUserW(
                    token,
                    path,
                    text,
                    None,
                    None,
                    false,
                    flags,
                    Some(environment.cast_const()),
                    directory,
                    &startup,
                    &mut started,
                );
                let _ = DestroyEnvironmentBlock(environment);
                done
            }
        }
    };
    if let Err(error) = done {
        if error.code() == ERROR_ELEVATION_REQUIRED.to_hresult() {
            let text = "it needs the rights of an administrator, which only somebody at the PC \
                        can give it";
            return Err(io::Error::other(text));
        }
        return Err(error.into());
    }
    // SAFETY: both handles are new, and nobody else has them.
    unsafe {
        let thread = OwnedHandle::from_raw_handle(started.hThread.0);
        let process = Process {
            handle: OwnedHandle::from_raw_handle(started.hProcess.0),
            id: started.dwProcessId,
        };
        if let Some(job) = program.job
            && let Err(error) =
                AssignProcessToJobObject(HANDLE(job.handle.as_raw_handle()), started.hProcess)
        {
            process.end();
            return Err(error.into());
        }
        ResumeThread(HANDLE(thread.as_raw_handle()));
        Ok(process)
    }
}

/// The names of all programs in a session, in lower case.
pub fn running(session: u32) -> io::Result<Vec<String>> {
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..PROCESSENTRY32W::default()
    };
    let mut names = Vec::new();
    // SAFETY: the structure is as large as it says, and the handle is closed again.
    unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?;
        let _closes = OwnedHandle::from_raw_handle(list.0);
        let mut found = Process32FirstW(list, &mut entry);
        while found.is_ok() {
            let mut its = 0;
            let asked = ProcessIdToSessionId(entry.th32ProcessID, &mut its);
            if asked.is_ok() && its == session {
                let name = entry.szExeFile;
                let end = name.iter().position(|unit| *unit == 0);
                let name = String::from_utf16_lossy(&name[..end.unwrap_or(name.len())]);
                names.push(name.to_lowercase());
            }
            found = Process32NextW(list, &mut entry);
        }
    }
    Ok(names)
}

// ---- Jobs ----

/// All that some programs have started.
pub struct Job {
    handle: OwnedHandle,
    name: String,
}

impl Job {
    /// The user may look into it, but not change it.
    pub fn new(user: &User) -> io::Result<Self> {
        let name = format!(r"Global\{}", random_name());
        let descriptor = user.only(&format!("{JOB_OBJECT_QUERY:#x}"))?;
        let attributes = descriptor.attributes();
        // SAFETY: the name and the attributes live long enough. The handle is new.
        let handle = unsafe {
            let handle = CreateJobObjectW(Some(&attributes), &HSTRING::from(&name))?;
            OwnedHandle::from_raw_handle(handle.0)
        };
        Ok(Self { handle, name })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn is_empty(&self) -> bool {
        let mut about = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: the structure is as large as it says.
        let asked = unsafe {
            QueryInformationJobObject(
                Some(HANDLE(self.handle.as_raw_handle())),
                JobObjectBasicAccountingInformation,
                (&raw mut about).cast(),
                size_of_val(&about) as u32,
                None,
            )
        };
        asked.is_ok() && about.ActiveProcesses == 0
    }

    /// Ends all programs in it. Unsaved work is lost.
    pub fn end(&self) -> io::Result<()> {
        // SAFETY: takes no pointers.
        unsafe { TerminateJobObject(HANDLE(self.handle.as_raw_handle()), 1) }?;
        Ok(())
    }
}

/// Opens a job that another process has made. Only good for looking into it.
pub fn open_job(name: &str) -> io::Result<OwnedHandle> {
    // SAFETY: the name lives long enough. The handle is new.
    unsafe {
        let handle = OpenJobObjectW(JOB_OBJECT_QUERY, false, &HSTRING::from(name))?;
        Ok(OwnedHandle::from_raw_handle(handle.0))
    }
}

// ---- Pipes ----

/// Three pipes to a program that runs as a user. A service cannot pass handles on to
/// another session, so the pipes have names. Nobody can guess them, only the user can
/// open them, once, and [`Pipes::wait_for`] checks who has.
pub struct Pipes {
    name: String,
    pub input: NamedPipeServer,
    pub output: NamedPipeServer,
    pub log: NamedPipeServer,
}

impl Pipes {
    pub fn new(user: &User) -> io::Result<Self> {
        let name = random_name();
        let descriptor = user.only("GRGW")?;
        let mut attributes = descriptor.attributes();
        let mut open = |what: &str, is_input: bool| {
            let mut options = ServerOptions::new();
            options
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .max_instances(1)
                .pipe_mode(PipeMode::Byte)
                .access_inbound(!is_input)
                .access_outbound(is_input)
                .in_buffer_size(1 << 20)
                .out_buffer_size(1 << 20);
            let attributes = (&raw mut attributes).cast();
            // SAFETY: the attributes live until the call returns.
            unsafe { options.create_with_security_attributes_raw(path_of(&name, what), attributes) }
        };
        let (input, output, log) = (open("in", true)?, open("out", false)?, open("log", false)?);
        Ok(Self {
            input,
            output,
            log,
            name,
        })
    }

    /// For [`open_pipes`] in the other program.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Waits until `process`, and nobody else, has opened all of them.
    pub async fn wait_for(&self, process: &Process) -> io::Result<()> {
        for pipe in [&self.input, &self.output, &self.log] {
            let connected = timeout(START_TIME, pipe.connect()).await;
            connected.map_err(|_| match process.status() {
                Some(status) => io::Error::other(format!("it has ended ({status})")),
                None => io::ErrorKind::TimedOut.into(),
            })??;
            let mut client = 0;
            // SAFETY: the number is written here.
            unsafe { GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut client) }?;
            if client != process.id {
                return Err(io::Error::other("another program has opened its pipe"));
            }
        }
        Ok(())
    }
}

fn path_of(name: &str, what: &str) -> String {
    format!(r"\\.\pipe\{name}-{what}")
}

/// What to read from, what to write to, and where the log goes.
pub fn open_pipes(name: &str) -> io::Result<[File; 3]> {
    let read = OpenOptions::new().read(true).open(path_of(name, "in"))?;
    let write = |what| OpenOptions::new().write(true).open(path_of(name, what));
    Ok([read, write("out")?, write("log")?])
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn this_user() -> User {
        User {
            token: None,
            sid: sid_of(&own_token().unwrap()).unwrap(),
        }
    }

    fn cmd() -> PathBuf {
        Path::new(&env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe")
    }

    #[test]
    fn a_program_says_whether_it_is_for_the_console() {
        assert!(is_for_console(&cmd()).unwrap());
        assert!(!is_for_console(&cmd().with_file_name("notepad.exe")).unwrap());
        assert!(is_for_console(Path::new(r"C:\nothing.exe")).is_err());
        assert!(console().unwrap().is_file());
    }

    #[test]
    fn a_job_knows_whether_its_programs_run_and_ends_them() {
        let user = this_user();
        assert!(user.sid.starts_with("S-1-"), "{}", user.sid);
        let job = Job::new(&user).unwrap();
        assert!(job.is_empty());
        let program = Program {
            path: &cmd(),
            arguments: "/c pause",
            job: Some(&job),
            is_app: false,
        };
        let process = start(&user, &program).unwrap();
        assert!(!job.is_empty());
        open_job(job.name()).unwrap();
        job.end().unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while !job.is_empty() || process.status().is_none() {
            assert!(Instant::now() < until, "it runs on");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[tokio::test]
    async fn only_the_right_program_can_be_at_the_other_end() {
        let user = this_user();
        let pipes = Pipes::new(&user).unwrap();
        let program = Program {
            path: &cmd(),
            arguments: "/c pause",
            job: None,
            is_app: false,
        };
        let other = start(&user, &program).unwrap();
        let _ours = open_pipes(pipes.name()).unwrap();
        assert!(open_pipes(pipes.name()).is_err(), "it was opened twice");
        let refused = pipes.wait_for(&other).await.unwrap_err();
        assert!(refused.to_string().contains("another program"), "{refused}");
        other.end();
    }

    #[test]
    fn this_program_runs_in_its_session() {
        let mut session = 0;
        // SAFETY: the number is written here.
        unsafe { ProcessIdToSessionId(std::process::id(), &mut session) }.unwrap();
        let name = env::current_exe().unwrap();
        let name = name.file_name().unwrap().to_string_lossy().to_lowercase();
        assert!(running(session).unwrap().contains(&name));
    }
}
