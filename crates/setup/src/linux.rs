//! The user's own programs, and the menu of the desktop.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use directories::BaseDirs;

use crate::{Programs, State, Step};

const ENTRY: &str = include_str!("../../../dist/roamer.desktop");
const ICON: &str = include_str!("../../../dist/roamer.svg");

fn base() -> io::Result<BaseDirs> {
    BaseDirs::new().ok_or_else(|| io::Error::other("could not find your home directory"))
}

/// The same place as in dist/roamer-agent.service.
pub fn programs() -> io::Result<PathBuf> {
    Ok(base()?.home_dir().join(".local/bin"))
}

pub fn licences() -> io::Result<PathBuf> {
    Ok(base()?.data_local_dir().join("doc/roamer"))
}

/// The entry of the menu, and its icon.
fn menu() -> io::Result<[PathBuf; 2]> {
    let data = base()?.data_local_dir().to_owned();
    Ok([
        data.join("applications/roamer.desktop"),
        data.join("icons/hicolor/scalable/apps/roamer.svg"),
    ])
}

/// The desktop may not look for programs in the user's own place.
fn entry(program: &Path) -> String {
    let mut quoted = String::new();
    for character in program.to_string_lossy().chars() {
        match character {
            // The file and the command in it each take one backslash away.
            '\\' => quoted.push_str(r"\\\\"),
            '"' | '`' | '$' => {
                quoted.push_str(r"\\");
                quoted.push(character);
            }
            '%' => quoted.push_str("%%"),
            other => quoted.push(other),
        }
    }
    ENTRY.replace("Exec=roamer-gui", &format!("Exec=\"{quoted}\""))
}

pub fn is_in_menu(programs: &Programs) -> bool {
    let wanted = entry(&programs.path("roamer-gui"));
    menu().is_ok_and(|[file, _]| fs::read_to_string(file).is_ok_and(|found| found == wanted))
}

pub fn add_to_menu(programs: &Programs) -> io::Result<()> {
    let [file, icon] = menu()?;
    for (path, content) in [
        (icon, ICON.to_owned()),
        (file, entry(&programs.path("roamer-gui"))),
    ] {
        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory)?;
        }
        fs::write(path, content)?;
    }
    Ok(())
}

pub fn remove_from_menu(_: &Programs) -> io::Result<()> {
    let files = menu()?;
    files.iter().try_for_each(|file| crate::take_away(file))
}

/// Whether the service of the agent needs the programs, too.
pub fn is_host() -> bool {
    let unit = "systemd/user/roamer-agent.service";
    base().is_ok_and(|base| base.config_dir().join(unit).exists())
}

pub fn about_programs(programs: &Programs) -> String {
    format!(
        "Copies the programs to {} and adds Roamer to the menu of your desktop.",
        programs.directory().display()
    )
}

pub fn has(program: &str) -> bool {
    let path = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&path).any(|directory| directory.join(program).is_file())
}

/// How to install packages of Debian, if this is Debian or a relative of it.
pub fn install_command(packages: &[&str]) -> Option<String> {
    has("apt-get").then(|| format!("sudo apt install {}", packages.join(" ")))
}

pub fn more_steps() -> Vec<Step> {
    let viewer = env::current_exe().map(|this| this.with_file_name("roamer-viewer"));
    let viewer = viewer.unwrap_or_else(|_| "roamer-viewer".into());
    let check = Command::new(viewer)
        .arg("check")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let is_wayland = check.is_ok_and(|status| status.success());
    let command = || install_command(&["freerdp3-x11"]);
    let state = match (has("xfreerdp3"), is_wayland) {
        (true, _) => State::Done,
        (false, true) => State::Optional(command()),
        (false, false) => State::Yours(command()),
    };
    let about = if is_wayland {
        "Shows the apps of Windows computers. For those of Linux computers, Roamer does \
         not need it here."
    } else {
        "Shows the apps. Roamer's own viewer needs a Wayland desktop, and this is not one."
    };
    vec![Step {
        name: "FreeRDP 3",
        about: about.to_owned(),
        state,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_finds_programs_in_odd_places() {
        let line = |path: &str| {
            let entry = entry(Path::new(path));
            entry
                .lines()
                .find(|line| line.starts_with("Exec="))
                .unwrap()
                .to_owned()
        };
        let simple = line("/home/a b/.local/bin/roamer-gui");
        assert_eq!(simple, r#"Exec="/home/a b/.local/bin/roamer-gui""#);
        assert_eq!(line(r#"/$x"y%f"#), r#"Exec="/\\$x\\"y%%f""#);
    }
}
