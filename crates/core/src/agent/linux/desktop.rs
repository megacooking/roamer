//! Finds apps in `.desktop` files.
//!
//! `freedesktop-desktop-entry` reads the files. The `Exec` line is split here,
//! because version 0.8.4 of that crate expands `%i` wrongly and leaves codes
//! inside an argument as they are.

use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

use freedesktop_desktop_entry::{DesktopEntry, get_languages_from_env};
use roamer_protocol::message::{App, AppId};
use tracing::debug;

/// How to start an app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launcher {
    pub app: App,
    /// The program and its arguments. They never go through a shell.
    pub command: Vec<String>,
    pub directory: Option<PathBuf>,
    /// A name or a path.
    pub icon: Option<String>,
}

/// The directories to search, most important first.
pub fn application_directories() -> Vec<PathBuf> {
    let set = |name| env::var_os(name).filter(|value| !value.is_empty());
    let home = set("XDG_DATA_HOME").map(PathBuf::from).or_else(|| {
        let home = set("HOME")?;
        Some(Path::new(&home).join(".local/share"))
    });
    let system = set("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let all = home.into_iter().chain(env::split_paths(&system));
    all.map(|directory| directory.join("applications"))
        .collect()
}

/// Reads every app that a menu would show.
pub fn find(directories: &[PathBuf]) -> BTreeMap<AppId, Launcher> {
    let locales = get_languages_from_env();
    let mut files = BTreeMap::new();
    for directory in directories {
        collect(directory, "", &mut files);
    }
    let launchers = files.into_iter().filter_map(|(id, path)| {
        let launcher = read(&id, &path, &locales);
        if launcher.is_none() {
            debug!(path = %path.display(), "not an app to list");
        }
        launcher.map(|launcher| (launcher.app.id.clone(), launcher))
    });
    launchers.collect()
}

/// The ID of `kde/okular.desktop` is `kde-okular`. The first file with an ID
/// wins, also if it only hides the app.
fn collect(directory: &Path, prefix: &str, files: &mut BTreeMap<String, PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        let Some(name) = name.to_str() else { continue };
        // Real directories only, so that a link cannot make this go in circles.
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            collect(&path, &format!("{prefix}{name}-"), files);
        } else if let Some(stem) = name.strip_suffix(".desktop") {
            files.entry(format!("{prefix}{stem}")).or_insert(path);
        }
    }
}

fn read(id: &str, path: &Path, locales: &[String]) -> Option<Launcher> {
    let entry = DesktopEntry::from_path(path, Some(locales)).ok()?;
    // An app in a terminal would need one chosen for it, so those are left out.
    if entry.type_() != Some("Application")
        || entry.no_display()
        || entry.hidden()
        || entry.terminal()
    {
        return None;
    }
    if entry
        .try_exec()
        .is_some_and(|program| !is_installed(program))
    {
        return None;
    }
    let name = entry.name(locales)?.into_owned();
    let command = split_exec(entry.exec()?, entry.icon(), &name, path)?;
    Some(Launcher {
        app: App {
            id: id.parse().ok()?,
            name,
        },
        command,
        directory: entry.path().filter(|p| !p.is_empty()).map(PathBuf::from),
        icon: entry.icon().map(str::to_owned),
    })
}

fn is_installed(program: &str) -> bool {
    let executable = |path: &Path| {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if program.contains('/') {
        return executable(Path::new(program));
    }
    let path = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&path).any(|directory| executable(&directory.join(program)))
}

/// Splits an `Exec` value as the Desktop Entry Specification says.
///
/// No files are opened, so the codes for files and addresses become nothing.
/// Returns `None` if the line breaks the rules.
fn split_exec(exec: &str, icon: Option<&str>, name: &str, path: &Path) -> Option<Vec<String>> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    // Tells an empty argument from none: "" is one, and an unused %f is not.
    let mut is_argument = false;
    let mut in_quotes = false;
    let mut characters = exec.chars();
    while let Some(c) = characters.next() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                is_argument = true;
            }
            '\\' => {
                current.push(characters.next()?);
                is_argument = true;
            }
            ' ' | '\t' | '\n' if !in_quotes => {
                if std::mem::take(&mut is_argument) {
                    arguments.push(std::mem::take(&mut current));
                }
            }
            '%' => match characters.next()? {
                '%' => {
                    current.push('%');
                    is_argument = true;
                }
                'c' => {
                    current.push_str(name);
                    is_argument = true;
                }
                'k' => {
                    current.push_str(path.to_str()?);
                    is_argument = true;
                }
                'i' => {
                    if let Some(icon) = icon.filter(|icon| !icon.is_empty()) {
                        arguments.push("--icon".to_owned());
                        current.push_str(icon);
                        is_argument = true;
                    }
                }
                // Files and addresses, and codes that the specification has dropped.
                'f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm' => {}
                _ => return None,
            },
            c => {
                current.push(c);
                is_argument = true;
            }
        }
    }
    if in_quotes {
        return None;
    }
    if is_argument {
        arguments.push(current);
    }
    let program = arguments.first()?;
    (!program.is_empty()).then_some(arguments)
}

#[cfg(test)]
mod tests {
    use roamer_setup::Shortcuts;

    use super::*;

    fn split(exec: &str) -> Option<Vec<String>> {
        split_exec(exec, Some("pic"), "My App", Path::new("/a/b.desktop"))
    }

    #[test]
    fn exec_lines_follow_the_specification() {
        for (exec, expected) in [
            ("app", &["app"][..]),
            ("app --new %U", &["app", "--new"]),
            (
                "app %i --title %c",
                &["app", "--icon", "pic", "--title", "My App"],
            ),
            ("app %k 100%%", &["app", "/a/b.desktop", "100%"]),
            ("app vcd://%f x", &["app", "vcd://", "x"]),
            (
                r#""/opt/My App/run" "" "a\"b\$c\\d""#,
                &["/opt/My App/run", "", r#"a"b$c\d"#],
            ),
            ("env A=1 app", &["env", "A=1", "app"]),
            // A shell would run these. Here they are plain text.
            (
                "app ; rm $HOME `id` | x > y",
                &["app", ";", "rm", "$HOME", "`id`", "|", "x", ">", "y"],
            ),
        ] {
            assert_eq!(
                split(exec).as_deref(),
                Some(
                    expected
                        .iter()
                        .map(|s| s.to_string())
                        .collect::<Vec<_>>()
                        .as_slice()
                ),
                "{exec}"
            );
        }
    }

    #[test]
    fn broken_exec_lines_are_not_guessed_at() {
        for bad in [
            "", "  ", "%U", "\"app", "app %z", "app %", "app \\", "\"\" x",
        ] {
            assert_eq!(split(bad), None, "{bad:?}");
        }
    }

    /// These entries are for desktops, and this reads them as a desktop does.
    #[test]
    fn an_app_of_another_computer_cannot_change_its_entry() {
        let place = tempfile::tempdir().unwrap();
        let program = place.path().join("a $b \"c% `d` \\e");
        fs::write(&program, "").unwrap();
        let menu = place.path().join("menu");
        let shortcuts = Shortcuts::to(menu.clone(), program.clone());
        let names = [
            "box",
            r"my box \",
            "--state=/evil",
            "--",
            "a\" ; touch /evil; \"",
            "$HOME `id` $(id) %f %U %% %c",
            r#"\" \\" \n \s"#,
            "it's",
        ];
        for (number, host) in names.iter().enumerate() {
            let app = names[names.len() - 1 - number].replace(['\\', '/'], "|");
            let name = format!("{host}\nExec=evil\n[Desktop Action x]\n");
            shortcuts.add(host, &app, &name).unwrap();
            let found = find(std::slice::from_ref(&menu));
            let [(_, launcher)] = &found.iter().collect::<Vec<_>>()[..] else {
                panic!("{found:?}");
            };
            let program = program.to_str().unwrap();
            assert_eq!(launcher.command, [program, "launch", "--", host, &app]);
            shortcuts.remove(host, &app).unwrap();
            assert!(find(std::slice::from_ref(&menu)).is_empty());
        }
    }

    #[test]
    fn finds_what_a_menu_would_show() {
        let (user, system) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let write = |directory: &Path, file: &str, lines: &str| {
            let path = directory.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(
                path,
                format!("[Desktop Entry]\nType=Application\n{lines}\n"),
            )
            .unwrap();
        };
        write(system.path(), "edit.desktop", "Name=Edit\nExec=edit %F");
        write(
            system.path(),
            "kde/view.desktop",
            "Name=View\nExec=view\nPath=/srv",
        );
        write(system.path(), "changed.desktop", "Name=Old\nExec=old");
        write(user.path(), "changed.desktop", "Name=New\nExec=new");
        write(
            system.path(),
            "removed.desktop",
            "Name=Removed\nExec=removed",
        );
        write(
            user.path(),
            "removed.desktop",
            "Name=Removed\nExec=removed\nHidden=true",
        );
        write(
            system.path(),
            "helper.desktop",
            "Name=H\nExec=h\nNoDisplay=true",
        );
        write(
            system.path(),
            "top.desktop",
            "Name=Top\nExec=top\nTerminal=true",
        );
        write(
            system.path(),
            "gone.desktop",
            "Name=Gone\nExec=g\nTryExec=/no/such/file",
        );
        write(
            system.path(),
            "broken.desktop",
            "Name=Broken\nExec=\"broken",
        );
        write(system.path(), "link.desktop", "Type=Link\nName=Link\nURL=x");

        let directories = [user.path().to_owned(), system.path().to_owned()];
        let found = find(&directories);
        let shown: Vec<_> = found
            .values()
            .map(|l| (l.app.id.as_str(), l.app.name.as_str()))
            .collect();
        assert_eq!(
            shown,
            [("changed", "New"), ("edit", "Edit"), ("kde-view", "View")]
        );
        let view = &found[&"kde-view".parse().unwrap()];
        assert_eq!(view.directory.as_deref(), Some(Path::new("/srv")));
    }
}
