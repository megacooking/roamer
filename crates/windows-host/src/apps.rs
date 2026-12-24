//! Which windows belong to the apps of the session. The others stay private.

#![expect(unsafe_code, reason = "Windows has a C interface")]

use std::{
    collections::HashMap,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{HANDLE, HWND},
        System::{
            JobObjects::IsProcessInJob,
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
        },
        UI::WindowsAndMessaging::GetWindowThreadProcessId,
    },
    core::{BOOL, PWSTR},
};

use crate::window;

/// Windows gives the number of a process to another one later.
const REMEMBER: Duration = Duration::from_secs(1);

/// The agent has started each app in a job, and all that they start is in there, too.
///
/// But some programs hand over to one that runs already, or to one that Windows starts,
/// as Notepad does. So a program with the name of the app counts, too.
pub struct Apps {
    jobs: Vec<OwnedHandle>,
    /// The names of the files, in lower case.
    names: Vec<String>,
    known: HashMap<u32, (bool, Instant)>,
}

impl Apps {
    /// The jobs only have to be good for looking into them.
    pub fn new(jobs: Vec<OwnedHandle>, programs: &[impl AsRef<Path>]) -> Self {
        let names = programs.iter().filter_map(|it| name(it.as_ref()));
        Self {
            jobs,
            names: names.collect(),
            known: HashMap::new(),
        }
    }

    /// Whether a window is one of an app.
    pub fn have(&mut self, window: HWND) -> bool {
        let mut process = 0;
        // SAFETY: the number is written here.
        if unsafe { GetWindowThreadProcessId(window, Some(&mut process)) } == 0 {
            return false;
        }
        let now = Instant::now();
        let is_app = match self.known.get(&process) {
            Some((is_app, at)) if now - *at < REMEMBER => *is_app,
            _ => {
                let is_app = self.have_process(process);
                self.known.insert(process, (is_app, now));
                is_app
            }
        };
        is_app && !window::is_of_desktop(window, process)
    }

    fn have_process(&self, process: u32) -> bool {
        // SAFETY: the handle is closed again, and the text has the length that it says.
        unsafe {
            let access = PROCESS_QUERY_LIMITED_INFORMATION;
            let Ok(process) = OpenProcess(access, false, process) else {
                return false;
            };
            let process = OwnedHandle::from_raw_handle(process.0);
            let handle = HANDLE(process.as_raw_handle());
            let is_in = |job: &OwnedHandle| {
                let mut is_in = BOOL::default();
                let job = HANDLE(job.as_raw_handle());
                IsProcessInJob(handle, Some(job), &mut is_in).is_ok() && is_in.as_bool()
            };
            if self.jobs.iter().any(is_in) {
                return true;
            }
            let mut path = vec![0; 32_768];
            let mut length = path.len() as u32;
            let text = PWSTR(path.as_mut_ptr());
            let asked = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, text, &mut length);
            let path = String::from_utf16_lossy(&path[..length as usize]);
            let name = name(Path::new(&path));
            asked.is_ok() && name.is_some_and(|name| self.names.contains(&name))
        }
    }
}

fn name(program: &Path) -> Option<String> {
    Some(program.file_name()?.to_str()?.to_lowercase())
}
