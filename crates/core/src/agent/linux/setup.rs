//! Makes the agent a service of this user, and undoes that.
//!
//! All of it is in the user's home directory. What needs more than that, such as packages
//! or a firewall, is only shown as a command.

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use roamer_setup::{Programs, State, Step, has, install_command};

use crate::agent::directory;

pub const UNIT: &str = "roamer-agent.service";
const UNIT_FILE: &str = include_str!("../../../../../dist/roamer-agent.service");
const PROGRAMS: [&str; 2] = ["roamer-agent", "roamer-compositor"];
/// The packages of Debian trixie that have the libraries that the compositor needs itself.
const LIBRARIES: [(&str, &str); 4] = [
    ("libavcodec.so", "libavcodec61"),
    ("libavutil.so", "libavutil59"),
    ("libgbm.so", "libgbm1"),
    ("libxkbcommon.so", "libxkbcommon0"),
];

/// Nothing to choose here. Windows has something.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Choices {}

impl Choices {
    pub fn are_enough(&self) -> bool {
        true
    }
}

fn base() -> io::Result<directories::BaseDirs> {
    let base = directories::BaseDirs::new();
    base.ok_or_else(|| io::Error::other("could not find your home directory"))
}

fn unit() -> io::Result<PathBuf> {
    Ok(base()?.config_dir().join("systemd/user").join(UNIT))
}

/// Runs systemctl for the services of this user.
fn systemctl(arguments: &[&str]) -> io::Result<String> {
    let mut command = Command::new("systemctl");
    let output = command.arg("--user").args(arguments).output();
    let output = output
        .map_err(|error| io::Error::new(error.kind(), format!("could not run systemctl: {error}")));
    let output = output?;
    if !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(io::Error::other(format!("systemctl: {why}")));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

// ---- What is there ----

pub fn steps(_: &Choices) -> io::Result<Vec<Step>> {
    let programs = Programs::for_user()?;
    let mut steps = vec![about_service(&programs)];
    steps.extend(about_restart());
    steps.push(about_packages(&programs));
    steps.extend(about_gpu());
    steps.push(Step {
        name: "Sound",
        about: "Apps play their sound to other computers with PipeWire and WirePlumber. \
                Without them they are silent."
            .to_owned(),
        state: if has("pipewire") && has("wireplumber") {
            State::Done
        } else {
            State::Optional(install_command(&["pipewire", "wireplumber"]))
        },
    });
    steps.push(about_staying());
    steps.extend(about_firewall());
    Ok(steps)
}

fn about_service(programs: &Programs) -> Step {
    let missing = programs.missing(&PROGRAMS);
    let directory = programs.directory().display();
    let (about, state) = if missing.is_empty() {
        let about = format!(
            "Copies the programs to {directory}, and adds the service roamer-agent to your \
             account. It starts when you sign in. Only computers that you pair can use it, \
             and only for the apps that you choose."
        );
        let properties = ["show", "--property=ActiveState,UnitFileState", UNIT];
        let found = systemctl(&properties).unwrap_or_default();
        let runs = found.contains("ActiveState=active") && !found.contains("=disabled");
        match (runs, programs.are_ready(&PROGRAMS)) {
            (true, true) => (about, State::Done),
            _ => (about, State::Open),
        }
    } else {
        let missing = missing.join(" and ");
        let about = format!("This download lacks {missing}. Unpack all of it into one folder.");
        (about, State::Yours(None))
    };
    Step {
        name: "Run the agent",
        about,
        state,
    }
}

/// After an update, the old program runs on, because a restart ends the apps.
fn about_restart() -> Option<Step> {
    let running = systemctl(&["show", "--property=MainPID", UNIT]).ok()?;
    let process = running.trim().strip_prefix("MainPID=")?;
    let program = fs::read_link(format!("/proc/{process}/exe")).ok()?;
    program
        .to_string_lossy()
        .ends_with(" (deleted)")
        .then(|| Step {
            name: "Use the new version",
            about: "The agent still runs the version before. Restarting it ends the apps that \
                other computers run here."
                .to_owned(),
            state: State::Optional(Some(format!("systemctl --user restart {UNIT}"))),
        })
}

fn about_packages(programs: &Programs) -> Step {
    let compositor = [super::compositor(), programs.path("roamer-compositor")];
    let compositor = compositor.iter().find(|path| path.is_file());
    let libraries = compositor.map_or_else(Vec::new, |path| missing_libraries(path));
    let known = |library: &String| LIBRARIES.iter().find(|(name, _)| library.starts_with(name));
    let mut packages: Vec<_> = libraries.iter().filter_map(known).map(|it| it.1).collect();
    for (is_there, package) in [
        (has("Xwayland"), "xwayland"),
        (has("dbus-daemon"), "dbus-daemon"),
        (Path::new("/usr/share/X11/xkb").is_dir(), "xkb-data"),
    ] {
        if !is_there {
            packages.push(package);
        }
    }
    let mut about = "The apps need a few packages of your system. ".to_owned();
    let state = if packages.is_empty() && libraries.is_empty() {
        about += "They are all there.";
        State::Done
    } else {
        about += "Roamer does not install them itself.";
        if !libraries.is_empty() {
            let libraries = libraries.join(", ");
            about += &format!(
                " Missing here: {libraries}. The compositor in this download is built for \
                 Debian trixie. If your system has other versions of these, build it yourself."
            );
        }
        let command = install_command(&packages).filter(|_| !packages.is_empty());
        State::Yours(command)
    };
    Step {
        name: "Packages for the apps",
        about,
        state,
    }
}

/// The compositor loads these only when it finds a GPU, so nothing else misses them.
fn about_gpu() -> Option<Step> {
    let cards = fs::read_dir("/dev/dri").ok()?.flatten();
    let mut names = cards.map(|card| card.file_name());
    names.find(|name| name.to_string_lossy().starts_with("renderD"))?;
    let has_library = |name: &str| {
        let architecture = format!("/usr/lib/{}-linux-gnu", std::env::consts::ARCH);
        let places = [architecture.as_str(), "/usr/lib64", "/usr/lib"];
        let mut places = places.iter().map(Path::new);
        places.any(|place| place.join(name).exists())
    };
    let is_there = has_library("libEGL.so.1") && has_library("libGLESv2.so.2");
    Some(Step {
        name: "Draw with the GPU",
        about: "This computer has one. Apps, videos and games are faster with it.".to_owned(),
        state: if is_there {
            State::Done
        } else {
            State::Optional(install_command(&["libegl1", "libgles2", "libgl1-mesa-dri"]))
        },
    })
}

/// As ldd does it, which not every system has.
fn missing_libraries(program: &Path) -> Vec<String> {
    let listed = Command::new(program)
        .env("LD_TRACE_LOADED_OBJECTS", "1")
        .stdin(Stdio::null())
        .output();
    let listed = listed.map(|output| String::from_utf8_lossy(&output.stdout).into_owned());
    let listed = listed.unwrap_or_default();
    let missing = listed.lines().filter(|line| line.contains("not found"));
    let missing = missing.filter_map(|line| line.split_whitespace().next());
    missing.map(str::to_owned).collect()
}

fn about_staying() -> Step {
    let user = rustix::process::geteuid();
    let name = std::env::var("USER").unwrap_or_else(|_| user.as_raw().to_string());
    let is_on = Path::new("/var/lib/systemd/linger").join(&name).exists();
    Step {
        name: "Stay on when nobody is signed in",
        about: "Otherwise the agent, and with it the apps, end when you sign out. This starts \
                your services with the computer."
            .to_owned(),
        state: if is_on {
            State::Done
        } else {
            State::Optional(Some(format!("sudo loginctl enable-linger {name}")))
        },
    }
}

/// Nothing without a firewall that this knows.
fn about_firewall() -> Option<Step> {
    let ufw = fs::read_to_string("/etc/ufw/ufw.conf").unwrap_or_default();
    let command = if ufw.lines().any(|line| line.trim() == "ENABLED=yes") {
        "sudo ufw allow 47600/udp"
    } else if Path::new("/run/firewalld").is_dir() {
        "sudo firewall-cmd --permanent --add-port=47600/udp && sudo firewall-cmd --reload"
    } else {
        return None;
    };
    Some(Step {
        name: "Let other computers through the firewall",
        about: "This computer has a firewall. Only an administrator can see whether it lets \
                other computers reach UDP port 47600."
            .to_owned(),
        state: State::Optional(Some(command.to_owned())),
    })
}

// ---- Changes ----

pub fn set_up(_: &Choices) -> io::Result<()> {
    refuse_root()?;
    let programs = Programs::for_user()?;
    let missing = programs.missing(&PROGRAMS);
    if !missing.is_empty() {
        let missing = missing.join(" and ");
        let text = format!("this download lacks {missing}. Unpack all of it into one folder");
        return Err(io::Error::other(text));
    }
    // The window comes along, if the download has it.
    if programs.missing(&["roamer-gui"]).is_empty() {
        roamer_setup::set_up()?;
    } else {
        programs.copy()?;
    }
    let unit = unit()?;
    // Its owner may have changed it.
    if !unit.exists() {
        if let Some(directory) = unit.parent() {
            fs::create_dir_all(directory)?;
        }
        let new = unit.with_extension("new");
        fs::write(&new, UNIT_FILE)?;
        fs::rename(new, &unit)?;
    }
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", UNIT]).map(drop)
}

/// Ends all sessions, and forgets the paired computers. The programs stay as long as the
/// menu of the desktop has Roamer.
pub fn undo() -> io::Result<()> {
    refuse_root()?;
    let unit = unit()?;
    if unit.exists() {
        systemctl(&["disable", "--now", UNIT])?;
        fs::remove_file(&unit)?;
        systemctl(&["daemon-reload"])?;
    }
    if let Some(state) = directory::default().filter(|state| state.is_dir()) {
        fs::remove_dir_all(state)?;
    }
    if !roamer_setup::is_in_menu() {
        Programs::for_user()?.remove()?;
    }
    Ok(())
}

/// Whether the service is there, running or not.
pub fn is_set_up() -> bool {
    unit().is_ok_and(|unit| unit.exists())
}

fn refuse_root() -> io::Result<()> {
    if rustix::process::geteuid().is_root() {
        let text = "do not do this as root. The agent runs as the user whose apps it starts";
        return Err(io::Error::other(text));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_service_starts_the_program_that_is_copied() {
        let started = UNIT_FILE
            .lines()
            .find(|line| line.starts_with("ExecStart="));
        let place = Programs::for_user().unwrap().path("roamer-agent");
        let home = base().unwrap().home_dir().display().to_string();
        let place = place.display().to_string().replace(&home, "%h");
        assert_eq!(started.unwrap(), format!("ExecStart={place} serve"));
    }

    #[test]
    fn libraries_that_are_there_are_not_missing() {
        assert!(missing_libraries(&std::env::current_exe().unwrap()).is_empty());
    }
}
