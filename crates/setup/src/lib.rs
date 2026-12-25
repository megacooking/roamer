//! Sets Roamer up for one user, from the folder that the download unpacks to.
//!
//! Every step can be done again, and an interrupted one leaves the old file or the new
//! one. Nothing here needs an administrator.

mod files;
mod shortcuts;
#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(not(windows), path = "linux.rs")]
mod system;

use std::{
    env, fmt, fs, io,
    path::{Path, PathBuf},
};

pub use files::{copy, is_same, take_away};
pub use shortcuts::Shortcuts;
#[cfg(windows)]
pub use system::{Shortcut, ShortcutReader};
#[cfg(not(windows))]
pub use system::{has, install_command};

/// Something that a role needs, and what doing it changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub name: &'static str,
    /// In plain words, for somebody who decides whether Roamer may do it.
    pub about: String,
    pub state: State,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Done,
    /// Roamer does it when the user says so.
    Open,
    /// Only the owner of the computer can do it, for example with this command.
    Yours(Option<String>),
    /// Good to have. Roamer also works without it.
    Optional(Option<String>),
}

impl Step {
    /// Whether nothing works without it.
    pub fn is_missing(&self) -> bool {
        matches!(self.state, State::Open | State::Yours(_))
    }
}

/// For a terminal, in several lines.
impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (mark, command) = match &self.state {
            State::Done => ("done", None),
            State::Open => ("to do", None),
            State::Yours(command) => ("missing", command.as_ref()),
            State::Optional(command) => ("optional", command.as_ref()),
        };
        writeln!(f, "[{mark}] {}\n    {}", self.name, self.about)?;
        command.map_or(Ok(()), |command| writeln!(f, "    Run: {command}"))
    }
}

const ALL: [&str; 4] = ["roamer", "roamer-gui", "roamer-viewer", "roamer-compositor"];
/// What was the agent before `roamer` got its commands.
const OLD_AGENT: &str = "roamer-agent";
/// The folder with the licences of the programs in the download.
const LICENCES: &str = "licenses";

/// Where the programs are now, and where they stay.
#[derive(Debug, Clone)]
pub struct Programs {
    from: PathBuf,
    to: PathBuf,
    /// Where the licences go.
    licences: PathBuf,
}

impl Programs {
    /// From beside this program to where the user's own programs are.
    pub fn for_user() -> io::Result<Self> {
        Self::to(system::programs()?, system::licences()?)
    }

    pub fn to(to: PathBuf, licences: PathBuf) -> io::Result<Self> {
        let this = env::current_exe()?;
        let from = this.parent().unwrap_or(Path::new(".")).to_owned();
        Ok(Self { from, to, licences })
    }

    pub fn directory(&self) -> &Path {
        &self.to
    }

    pub fn path(&self, program: &str) -> PathBuf {
        self.to.join(file_name(program))
    }

    /// Whether this program itself runs from there.
    pub fn is_here(&self) -> bool {
        self.from == self.to
    }

    /// The files that came with the download, and where they go. Nothing else from that
    /// folder, because it may be the one with all downloads.
    fn come_along(&self) -> Vec<(PathBuf, PathBuf)> {
        let programs = ALL.iter().map(|name| file_name(name));
        let programs = programs.map(|name| (self.from.join(&name), self.to.join(name)));
        let licences = fs::read_dir(self.from.join(LICENCES)).into_iter().flatten();
        let licences = licences.flatten();
        let licences = licences.map(|it| (it.path(), self.licences.join(it.file_name())));
        let all = programs.chain(licences);
        all.filter(|(from, _)| from.is_file()).collect()
    }

    /// Whether these programs are in their place, and all that came along is the same.
    pub fn are_ready(&self, needed: &[&str]) -> bool {
        needed.iter().all(|program| self.path(program).is_file())
            && (self.is_here() || {
                let mut all = self.come_along().into_iter();
                all.all(|(from, to)| is_same(&from, &to))
            })
    }

    /// The programs that neither the download nor the place has.
    pub fn missing<'a>(&self, needed: &[&'a str]) -> Vec<&'a str> {
        let is_missing = |program: &&&str| {
            let name = file_name(program);
            !self.from.join(&name).is_file() && !self.to.join(name).is_file()
        };
        needed.iter().filter(is_missing).copied().collect()
    }

    pub fn copy(&self) -> io::Result<()> {
        if self.is_here() {
            return Ok(());
        }
        fs::create_dir_all(&self.to)?;
        fs::create_dir_all(&self.licences)?;
        for (from, to) in self.come_along() {
            copy(&from, &to).map_err(|error| {
                let what = format!("could not copy {}: {error}", from.display());
                io::Error::new(error.kind(), what)
            })?;
        }
        Ok(())
    }

    /// The program that ran the agent before, where the setup has put it.
    pub fn old_agent(&self) -> PathBuf {
        self.path(OLD_AGENT)
    }

    /// What the setup of the agent does about it.
    pub fn about_old_agent(&self) -> &'static str {
        if self.old_agent().exists() {
            " This replaces the program roamer-agent of an older version."
        } else {
            ""
        }
    }

    /// Leaves everything else in the folder alone.
    pub fn remove(&self) -> io::Result<()> {
        take_away(&self.old_agent())?;
        for name in ALL {
            take_away(&self.path(name))?;
        }
        if self.licences.is_dir() {
            fs::remove_dir_all(&self.licences)?;
        }
        Ok(())
    }
}

fn file_name(program: &str) -> String {
    format!("{program}{}", env::consts::EXE_SUFFIX)
}

// ---- The role of a client ----

const NEEDED: [&str; 2] = ["roamer-gui", "roamer-viewer"];

/// What it takes to use the apps of other computers.
pub fn steps() -> io::Result<Vec<Step>> {
    let programs = Programs::for_user()?;
    let missing = programs.missing(&NEEDED);
    let state = if !missing.is_empty() {
        State::Yours(None)
    } else if programs.are_ready(&NEEDED) && system::is_in_menu(&programs) {
        State::Done
    } else {
        State::Open
    };
    let about = if missing.is_empty() {
        system::about_programs(&programs)
    } else {
        let missing = missing.join(" and ");
        format!("This download lacks {missing}. Unpack all of it into one folder.")
    };
    let mut steps = vec![Step {
        name: "Install Roamer for your account",
        about,
        state,
    }];
    steps.extend(system::more_steps());
    Ok(steps)
}

pub fn set_up() -> io::Result<()> {
    let programs = Programs::for_user()?;
    let missing = programs.missing(&NEEDED);
    if !missing.is_empty() {
        let missing = missing.join(" and ");
        let text = format!("this download lacks {missing}. Unpack all of it into one folder");
        return Err(io::Error::other(text));
    }
    // Without a setup before, somebody has put the old agent there by hand, and may start it
    // in another way than the service.
    let was_set_up = programs.licences.is_dir();
    programs.copy()?;
    // On a host, the setup of the agent does this, once the service does not need it.
    if was_set_up && !system::is_host() {
        take_away(&programs.old_agent())?;
    }
    system::add_to_menu(&programs)
}

/// Whether the menu of the desktop has Roamer.
pub fn is_in_menu() -> bool {
    Programs::for_user().is_ok_and(|programs| system::is_in_menu(&programs))
}

/// Removes the programs, and the apps of other computers from the menu, which would start
/// nothing without them. The paired computers and their keys stay.
pub fn undo() -> io::Result<()> {
    if system::is_host() {
        let text = "other computers can still use the apps of this one. Undo that first";
        return Err(io::Error::other(text));
    }
    let programs = Programs::for_user()?;
    Shortcuts::for_user()?.remove_all()?;
    system::remove_from_menu(&programs)?;
    programs.remove()?;
    if cfg!(windows) {
        // It is only for Roamer. This does nothing if there is something else in it.
        let _ = fs::remove_dir(programs.directory());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(directory: &Path, name: &str, content: &str) {
        let path = directory.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn programs_are_copied_updated_and_removed_without_touching_others() {
        let place = tempfile::tempdir().unwrap();
        let (from, to) = (place.path().join("download"), place.path().join("Roamer"));
        let (gui, viewer) = (file_name("roamer-gui"), file_name("roamer-viewer"));
        write(&from, &gui, "one");
        write(&from, "private.txt", "not for others");
        let programs = Programs {
            from: from.clone(),
            to: to.clone(),
            licences: to.join(LICENCES),
        };
        assert_eq!(programs.missing(&NEEDED), ["roamer-viewer"]);
        write(&from, &viewer, "two");
        write(&from, "licenses/LICENSE", "text");
        assert!(programs.missing(&NEEDED).is_empty());
        assert!(!programs.are_ready(&NEEDED));
        for _ in 0..2 {
            programs.copy().unwrap();
            assert!(programs.are_ready(&NEEDED));
        }
        assert!(!to.join("private.txt").exists());
        assert!(to.join("licenses/LICENSE").exists());
        // A newer download.
        write(&from, &gui, "new");
        assert!(!programs.are_ready(&NEEDED));
        programs.copy().unwrap();
        assert_eq!(fs::read_to_string(to.join(&gui)).unwrap(), "new");
        assert!(programs.are_ready(&NEEDED));
        write(&to, "other.txt", "stays");
        write(&to, &file_name("roamer-agent"), "from an old version");
        for _ in 0..2 {
            programs.remove().unwrap();
        }
        let left: Vec<_> = fs::read_dir(&to).unwrap().flatten().collect();
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(from.join(&gui).exists());
    }
}
