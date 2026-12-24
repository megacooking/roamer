//! Finds apps from the shortcuts in the Start menu.
//!
//! Microsoft Store apps have no such shortcut, so they are left out.

use std::{
    collections::BTreeMap,
    env, fs, io,
    path::{Path, PathBuf},
};

use roamer_protocol::message::{App, AppId};
use sha2::{Digest, Sha256};
use tracing::debug;

use super::system::{Shortcut, ShortcutReader};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launcher {
    pub app: App,
    pub program: PathBuf,
    /// What the shortcut passes to the program. Often empty.
    pub arguments: String,
}

/// The Start menu of all users, and the one of whoever runs this program.
pub fn directories() -> Vec<PathBuf> {
    let menus = ["ProgramData", "APPDATA"]
        .into_iter()
        .filter_map(env::var_os);
    menus
        .map(|start| Path::new(&start).join(r"Microsoft\Windows\Start Menu\Programs"))
        .collect()
}

pub fn find(directories: &[PathBuf]) -> io::Result<BTreeMap<AppId, Launcher>> {
    let reader = ShortcutReader::new()?;
    let mut files = Vec::new();
    for directory in directories {
        collect(directory, &mut files);
    }
    let mut found = BTreeMap::new();
    for file in files {
        match reader.read(&file) {
            Ok(shortcut) => add(&mut found, &file, shortcut),
            Err(error) => debug!(path = %file.display(), %error, "not a shortcut to list"),
        }
    }
    Ok(found)
}

fn collect(directory: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut paths: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    // The order decides who gets the plain ID if two shortcuts share a name.
    paths.sort();
    for path in paths {
        if path.is_dir() && !path.is_symlink() {
            collect(&path, files);
        } else if has_extension(&path, "lnk") {
            files.push(path);
        }
    }
}

fn has_extension(path: &Path, wanted: &str) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case(wanted))
}

fn add(found: &mut BTreeMap<AppId, Launcher>, file: &Path, shortcut: Shortcut) {
    let Some(name) = file.file_stem().and_then(|name| name.to_str()) else {
        return;
    };
    // Documents, web pages and folders have shortcuts too.
    if !has_extension(&shortcut.target, "exe") || !shortcut.target.is_file() {
        return;
    }
    let plain = id_for(name);
    for number in 1.. {
        let id = match number {
            1 => plain.clone(),
            _ => format!("{plain}-{number}"),
        };
        let Ok(id) = AppId::try_from(id) else { return };
        match found.get(&id) {
            Some(other)
                if other.program == shortcut.target && other.arguments == shortcut.arguments =>
            {
                return;
            }
            Some(_) => {}
            None => {
                let app = App {
                    id: id.clone(),
                    name: name.to_owned(),
                };
                let launcher = Launcher {
                    app,
                    program: shortcut.target,
                    arguments: shortcut.arguments,
                };
                found.insert(id, launcher);
                return;
            }
        }
    }
}

/// Makes an ID that is also fine as the name of a RemoteApp: `Paint 3D`
/// becomes `paint-3d`.
fn id_for(name: &str) -> String {
    let mut id = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            id.push(c);
        } else if !id.is_empty() && !id.ends_with('-') {
            id.push('-');
        }
    }
    id.truncate(60);
    let id = id.trim_end_matches('-');
    // Letters that were dropped may be all that tells two names apart.
    if id.is_empty() || name.chars().any(|c| !c.is_ascii() && c.is_alphanumeric()) {
        let hash = hex::encode(&Sha256::digest(name)[..4]);
        return format!("{id}-{hash}").trim_start_matches('-').to_owned();
    }
    id.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_plain_and_different() {
        assert_eq!(id_for("Paint 3D"), "paint-3d");
        assert_eq!(
            id_for("7-Zip (x64)  File Manager"),
            "7-zip-x64-file-manager"
        );
        assert!(id_for(&"long ".repeat(50)).len() <= 60);
        let (one, two) = (id_for("メモ帳"), id_for("電卓"));
        assert_ne!(one, two);
        for id in [one, two, id_for("Éditeur"), id_for("!!")] {
            let plain = |c: char| c.is_ascii_alphanumeric() || c == '-';
            assert!(!id.is_empty() && id.chars().all(plain), "{id}");
        }
    }

    #[test]
    fn same_names_get_different_ids_and_copies_only_one() {
        let program = env::current_exe().unwrap();
        let mut found = BTreeMap::new();
        for (file, arguments) in [("a/Tool.lnk", ""), ("b/Tool.lnk", ""), ("c/Tool.lnk", "/x")] {
            let shortcut = Shortcut {
                target: program.clone(),
                arguments: arguments.to_owned(),
            };
            add(&mut found, Path::new(file), shortcut);
        }
        let ids: Vec<_> = found.keys().map(AppId::as_str).collect();
        assert_eq!(ids, ["tool", "tool-2"]);
    }
}
