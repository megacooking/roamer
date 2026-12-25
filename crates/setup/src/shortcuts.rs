//! The apps of other computers in the menu of this desktop.
//!
//! Each file says itself what it starts, so there is no list that could differ from the
//! files. The names in them come from the other computer, and nothing here trusts them.

use std::{fs, io, path::PathBuf};

use crate::{Programs, system};

/// How the arguments in all of these files begin.
const COMMAND: &str = "launch --";
/// File systems allow 255 bytes or more, and a name has two parts.
const LONGEST: usize = 50;

/// Where the files are, and the program that they start.
#[derive(Debug, Clone)]
pub struct Shortcuts {
    directory: PathBuf,
    program: PathBuf,
}

/// A file that Roamer has made.
#[derive(Debug)]
pub struct Added {
    file: PathBuf,
    arguments: String,
}

impl Added {
    pub fn starts(&self, host: &str, app: &str) -> bool {
        self.arguments == arguments(host, app)
    }
}

fn arguments(host: &str, app: &str) -> String {
    format!("{}{}", for_host(host), system::quoted(app))
}

fn for_host(host: &str) -> String {
    format!("{COMMAND} {} ", system::quoted(host))
}

impl Shortcuts {
    pub fn for_user() -> io::Result<Self> {
        // An update replaces this program and leaves it where it is.
        let program = Programs::for_user()?.path("roamer-gui");
        Ok(Self::to(system::shortcuts()?, program))
    }

    pub fn to(directory: PathBuf, program: PathBuf) -> Self {
        Self { directory, program }
    }

    pub fn all(&self) -> io::Result<Vec<Added>> {
        let files = match fs::read_dir(&self.directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            files => files?,
        };
        let files = files.flatten().map(|file| file.path()).collect();
        let mut found = system::read_shortcuts(files)?;
        found.retain(|(_, arguments)| arguments.starts_with(COMMAND));
        let found = found.into_iter();
        Ok(found
            .map(|(file, arguments)| Added { file, arguments })
            .collect())
    }

    /// Does it again if there is one already. The host is the name that it has here.
    pub fn add(&self, host: &str, app: &str, name: &str) -> io::Result<()> {
        if !self.program.is_file() {
            return Err(io::Error::other(
                "the menu can only start Roamer once it is set up for your account. Choose \
                 \"Set up Roamer\" in its window, or run: roamer setup",
            ));
        }
        for part in [host, app] {
            if part.contains(system::cannot_be_passed) {
                let text = format!("the menu cannot start something with the name {part:?}");
                return Err(io::Error::other(text));
            }
        }
        let known = self.all()?.into_iter().find(|it| it.starts(host, app));
        let label = format!("{} ({})", printable(name), printable(host));
        let file = match known {
            Some(known) => known.file,
            None => system::new_file(&self.directory, &label)?,
        };
        fs::create_dir_all(&self.directory)?;
        system::write_shortcut(&file, &self.program, &arguments(host, app), &label)
    }

    /// It is no error if there is none.
    pub fn remove(&self, host: &str, app: &str) -> io::Result<()> {
        self.remove_those(|it| it.starts(host, app))
    }

    pub fn remove_host(&self, host: &str) -> io::Result<()> {
        self.remove_those(|it| it.arguments.starts_with(&for_host(host)))
    }

    pub fn remove_all(&self) -> io::Result<()> {
        self.remove_those(|_| true)
    }

    fn remove_those(&self, is_unwanted: impl Fn(&Added) -> bool) -> io::Result<()> {
        for shortcut in self.all()?.into_iter().filter(is_unwanted) {
            crate::take_away(&shortcut.file)?;
        }
        system::tidy_up(&self.directory);
        Ok(())
    }
}

/// Without line breaks, and without what turns the direction of a text around.
fn printable(name: &str) -> String {
    let is_hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    let name: String = name.chars().filter(|c| !is_hidden(*c)).collect();
    name.trim().chars().take(LONGEST).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shortcuts() -> (tempfile::TempDir, Shortcuts) {
        let place = tempfile::tempdir().unwrap();
        let program = place
            .path()
            .join(format!("roamer-gui{}", std::env::consts::EXE_SUFFIX));
        fs::write(&program, "").unwrap();
        let shortcuts = Shortcuts::to(place.path().join("menu"), program);
        (place, shortcuts)
    }

    fn files(shortcuts: &Shortcuts) -> Vec<String> {
        let files = fs::read_dir(&shortcuts.directory).into_iter().flatten();
        let mut names: Vec<_> = files
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn an_app_is_added_once_and_removed_as_often_as_you_like() {
        let (_place, shortcuts) = shortcuts();
        shortcuts.remove("box", "editor").unwrap();
        for _ in 0..2 {
            shortcuts.add("box", "editor", "Editor").unwrap();
        }
        let [only] = &shortcuts.all().unwrap()[..] else {
            panic!("there is not one");
        };
        assert!(only.starts("box", "editor"));
        assert!(!only.starts("box", "edit") && !only.starts("bo", "editor"));
        // As somebody does it by hand.
        fs::remove_file(&only.file).unwrap();
        for _ in 0..2 {
            shortcuts.remove("box", "editor").unwrap();
        }
        assert!(files(&shortcuts).is_empty());
    }

    #[test]
    fn a_host_takes_only_its_own_apps_along() {
        let (_place, shortcuts) = shortcuts();
        for host in ["box", "box 2", "Box"] {
            for app in ["editor", "editor2"] {
                shortcuts.add(host, app, "Editor").unwrap();
            }
        }
        assert_eq!(shortcuts.all().unwrap().len(), 6);
        shortcuts.remove_host("box").unwrap();
        let left = shortcuts.all().unwrap();
        let has = |host| left.iter().any(|it| it.starts(host, "editor"));
        assert!(left.len() == 4 && !has("box") && has("box 2") && has("Box"));
    }

    #[test]
    fn files_of_others_stay() {
        let (_place, shortcuts) = shortcuts();
        shortcuts.add("box", "editor", "Editor").unwrap();
        let others = ["roamer.desktop", "roamer-app-mine.desktop", "Editor.lnk"];
        for name in others {
            fs::write(shortcuts.directory.join(name), "[Desktop Entry]\nExec=x\n").unwrap();
        }
        shortcuts.remove_all().unwrap();
        let mut others = others.to_vec();
        others.sort_unstable();
        assert_eq!(files(&shortcuts), others);
    }

    #[test]
    fn names_stay_in_the_menu_and_out_of_the_command() {
        let (_place, shortcuts) = shortcuts();
        let names = [
            "../../evil",
            "a\nExec=evil\r\nIcon=x",
            "..\\..\\evil:x",
            "\u{202e}txt.exe",
            "",
            "CON",
            &"\u{1f600}".repeat(400),
        ];
        for (number, name) in names.iter().enumerate() {
            shortcuts.add("box", &format!("app{number}"), name).unwrap();
        }
        assert_eq!(files(&shortcuts).len(), names.len());
        let all = shortcuts.all().unwrap();
        for number in 0..names.len() {
            assert!(
                all.iter()
                    .any(|it| it.starts("box", &format!("app{number}")))
            );
        }
        // Whoever adds one has to hear that it cannot work.
        assert!(shortcuts.add("box\nExec=evil", "editor", "Editor").is_err());
    }

    #[test]
    fn without_a_program_nothing_is_added() {
        let (place, _) = shortcuts();
        let shortcuts = Shortcuts::to(place.path().join("menu"), place.path().join("gone"));
        assert!(shortcuts.add("box", "editor", "Editor").is_err());
        assert!(files(&shortcuts).is_empty());
    }
}
