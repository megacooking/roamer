//! The user's own programs, the Start menu, and the list of places with commands.

#![allow(unsafe_code)]

use std::{
    env, io,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr,
};

use windows::{
    Win32::{
        Foundation::{LPARAM, WPARAM},
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize, IPersistFile,
        },
        UI::{
            Shell::{IShellLinkW, ShellLink},
            WindowsAndMessaging::{
                HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
            },
        },
    },
    core::{Interface, PCWSTR, w},
};
use windows_registry::{CURRENT_USER, Type};

use crate::{Programs, Step};

fn folder(variable: &str) -> io::Result<PathBuf> {
    let folder = env::var_os(variable).map(PathBuf::from);
    folder.ok_or_else(|| io::Error::other(format!("Windows does not say where {variable} is")))
}

pub fn programs() -> io::Result<PathBuf> {
    Ok(folder("LOCALAPPDATA")?.join(r"Programs\Roamer"))
}

pub fn licences() -> io::Result<PathBuf> {
    Ok(programs()?.join("licenses"))
}

fn shortcut() -> io::Result<PathBuf> {
    Ok(folder("APPDATA")?.join(r"Microsoft\Windows\Start Menu\Programs\Roamer.lnk"))
}

pub fn is_in_menu(programs: &Programs) -> bool {
    shortcut().is_ok_and(|shortcut| shortcut.is_file()) && is_in_path(programs.directory())
}

pub fn add_to_menu(programs: &Programs) -> io::Result<()> {
    make_shortcut(&programs.path("roamer-gui"), &shortcut()?)?;
    change_path(programs.directory(), true)
}

pub fn remove_from_menu(programs: &Programs) -> io::Result<()> {
    crate::take_away(&shortcut()?)?;
    change_path(programs.directory(), false)
}

/// The service has programs of its own.
pub fn is_host() -> bool {
    false
}

pub fn about_programs(programs: &Programs) -> String {
    format!(
        "Copies the programs to {}, adds Roamer to your Start menu, and lets your terminals \
         find the command roamer. It does not need an administrator.",
        programs.directory().display()
    )
}

pub fn more_steps() -> Vec<Step> {
    // Roamer offers to install FreeRDP when it needs it.
    Vec::new()
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

struct Com;

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: made only after a successful CoInitializeEx on this thread.
        unsafe { CoUninitialize() }
    }
}

fn make_shortcut(program: &Path, shortcut: &Path) -> io::Result<()> {
    if let Some(directory) = shortcut.parent() {
        std::fs::create_dir_all(directory)?;
    }
    let (program, shortcut) = (wide(program), wide(shortcut));
    // SAFETY: COM ends on this thread, after `link` and `file` are gone. The texts end with
    // a zero and live long enough.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _com = Com;
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(PCWSTR(program.as_ptr()))?;
        let file: IPersistFile = link.cast()?;
        file.Save(PCWSTR(shortcut.as_ptr()), true)?;
    }
    Ok(())
}

// ---- Path ----

fn is_place(entry: &str, place: &Path) -> bool {
    let entry = entry.trim().trim_end_matches('\\');
    entry.eq_ignore_ascii_case(&place.to_string_lossy())
}

fn is_in_path(place: &Path) -> bool {
    let path = CURRENT_USER.open("Environment");
    let path = path.and_then(|key| key.get_string("Path"));
    path.is_ok_and(|path| path.split(';').any(|entry| is_place(entry, place)))
}

/// Keeps everything else in it as it is.
fn change_path(place: &Path, wanted: bool) -> io::Result<()> {
    let key = CURRENT_USER.create("Environment")?;
    // It may contain names of variables, which Windows only replaces in this type.
    let expands = !matches!(key.get_type("Path"), Ok(Type::String));
    let old = match key.get_type("Path") {
        Ok(Type::String | Type::ExpandString) => key.get_string("Path")?,
        Ok(_) => {
            return Err(io::Error::other(
                "the setting Path of your account is no text",
            ));
        }
        Err(_) => String::new(),
    };
    let new = changed(&old, place, wanted);
    if new == old {
        return Ok(());
    }
    if expands {
        key.set_expand_string("Path", &new)?;
    } else {
        key.set_string("Path", &new)?;
    }
    // Explorer passes it on to the programs that it starts from now on.
    // SAFETY: the text lives long enough, and nobody wants an answer.
    unsafe {
        let what = LPARAM(w!("Environment").0 as isize);
        let how = SMTO_ABORTIFHUNG;
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            what,
            how,
            1000,
            Some(ptr::null_mut()),
        );
    }
    Ok(())
}

fn changed(path: &str, place: &Path, wanted: bool) -> String {
    let has = path.split(';').any(|entry| is_place(entry, place));
    match (has, wanted) {
        (false, true) if path.is_empty() => place.to_string_lossy().into_owned(),
        (false, true) => format!("{};{}", path.trim_end_matches(';'), place.display()),
        (true, false) => {
            let others = path.split(';').filter(|entry| !is_place(entry, place));
            others.collect::<Vec<_>>().join(";")
        }
        _ => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_path_gains_and_loses_only_one_place() {
        let place = Path::new(r"C:\Users\me\AppData\Local\Programs\Roamer");
        let old = r"%USERPROFILE%\go\bin;C:\Tools";
        let new = changed(old, place, true);
        assert_eq!(new, format!("{old};{}", place.display()));
        assert_eq!(changed(&new, place, true), new);
        assert_eq!(changed(&new, place, false), old);
        assert_eq!(changed(old, place, false), old);
        assert_eq!(changed("", place, true), place.to_string_lossy());
    }

    #[test]
    fn a_shortcut_can_be_made_again() {
        let directory = tempfile::tempdir().unwrap();
        let shortcut = directory.path().join("Menu").join("Roamer.lnk");
        for _ in 0..2 {
            make_shortcut(&env::current_exe().unwrap(), &shortcut).unwrap();
            assert!(shortcut.is_file());
        }
    }
}
