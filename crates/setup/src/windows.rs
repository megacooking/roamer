//! The user's own programs, the Start menu, and the list of places with commands.

#![allow(unsafe_code)]

use std::{
    env,
    ffi::OsStr,
    io,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr,
};

use windows::{
    Win32::{
        Foundation::{LPARAM, WPARAM},
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize, IPersistFile, STGM_READ,
        },
        UI::{
            Shell::{IShellLinkDataList, IShellLinkW, SLDF_HAS_DARWINID, ShellLink},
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

// ---- The apps of other computers ----

/// Only Roamer has files here.
pub fn shortcuts() -> io::Result<PathBuf> {
    Ok(folder("APPDATA")?.join(r"Microsoft\Windows\Start Menu\Programs\Roamer Apps"))
}

/// Windows has no way to write `%` in a shortcut, because it puts variables in there. The
/// others would need quotes that not all programs read alike.
pub fn cannot_be_passed(character: char) -> bool {
    character.is_control() || matches!(character, '%' | '"' | '\\')
}

pub fn quoted(argument: &str) -> String {
    format!("\"{argument}\"")
}

/// The Start menu shows the name of the file.
pub fn new_file(directory: &Path, label: &str) -> io::Result<PathBuf> {
    let allowed = |c: char| if r#"<>:"/\|?*"#.contains(c) { '_' } else { c };
    let label: String = label.chars().map(allowed).collect();
    let numbered = (2..).map(|number| format!("{label} {number}.lnk"));
    let names = std::iter::once(format!("{label}.lnk")).chain(numbered);
    let mut files = names.map(|name| directory.join(name));
    let file = files.find(|file| !file.exists());
    let file = file.expect("the numbers do not end");
    // Windows takes some names for a device, such as "NUL.x".
    if std::path::absolute(&file)? != file {
        let text = format!("Windows does not allow a shortcut with the name \"{label}\"");
        return Err(io::Error::other(text));
    }
    Ok(file)
}

pub fn read_shortcuts(files: Vec<PathBuf>) -> io::Result<Vec<(PathBuf, String)>> {
    let reader = ShortcutReader::new()?;
    let read = |file: PathBuf| {
        let shortcut = reader.read(&file).ok()?;
        let program = shortcut.target.file_name()?;
        let is_ours = program.eq_ignore_ascii_case("roamer-gui.exe");
        is_ours.then_some((file, shortcut.arguments))
    };
    Ok(files.into_iter().filter_map(read).collect())
}

pub fn write_shortcut(file: &Path, program: &Path, arguments: &str, _: &str) -> io::Result<()> {
    make_shortcut(program, arguments, file)
}

pub fn tidy_up(directory: &Path) {
    // Does nothing while there is something in it.
    let _ = std::fs::remove_dir(directory);
}

// ---- Roamer itself ----

pub fn is_in_menu(programs: &Programs) -> bool {
    shortcut().is_ok_and(|shortcut| shortcut.is_file()) && is_in_path(programs.directory())
}

pub fn add_to_menu(programs: &Programs) -> io::Result<()> {
    make_shortcut(&programs.path("roamer-gui"), "", &shortcut()?)?;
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

// ---- Files of shortcuts ----

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn until_zero(text: &[u16]) -> String {
    let end = text.iter().position(|unit| *unit == 0);
    String::from_utf16_lossy(&text[..end.unwrap_or(text.len())])
}

/// COM belongs to one thread, so this cannot leave it.
struct Com(#[expect(dead_code, reason = "keeps this on one thread")] *const ());

impl Com {
    fn new() -> io::Result<Self> {
        // SAFETY: dropping this ends it again, on the same thread.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
        Ok(Self(ptr::null()))
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: made only after a successful CoInitializeEx on this thread. Whoever has
        // one drops what came from COM before.
        unsafe { CoUninitialize() }
    }
}

fn make_shortcut(program: &Path, arguments: &str, shortcut: &Path) -> io::Result<()> {
    if let Some(directory) = shortcut.parent() {
        std::fs::create_dir_all(directory)?;
    }
    let (program, arguments, shortcut) = (wide(program), wide(arguments), wide(shortcut));
    let _com = Com::new()?;
    // SAFETY: COM ends on this thread, after `link` and `file` are gone. The texts end with
    // a zero and live long enough.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(PCWSTR(program.as_ptr()))?;
        link.SetArguments(PCWSTR(arguments.as_ptr()))?;
        let file: IPersistFile = link.cast()?;
        file.Save(PCWSTR(shortcut.as_ptr()), true)?;
    }
    Ok(())
}

pub struct Shortcut {
    pub target: PathBuf,
    pub arguments: String,
}

/// Reads the shortcuts of all programs.
pub struct ShortcutReader(#[expect(dead_code, reason = "ends COM when this is dropped")] Com);

impl ShortcutReader {
    pub fn new() -> io::Result<Self> {
        Ok(Self(Com::new()?))
    }

    pub fn read(&self, path: &Path) -> io::Result<Shortcut> {
        // SAFETY: COM is ready on this thread for as long as `self` lives.
        let link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }?;
        let file: IPersistFile = link.cast()?;
        let path = wide(path);
        // SAFETY: `path` ends with a zero and lives long enough.
        unsafe { file.Load(PCWSTR(path.as_ptr()), STGM_READ) }?;
        // Some installers make shortcuts that name a product instead of a program.
        // Their path is only the file with the icon.
        // SAFETY: takes no pointers from here.
        let flags = unsafe { link.cast::<IShellLinkDataList>()?.GetFlags() }?;
        if flags & SLDF_HAS_DARWINID.0 as u32 != 0 {
            return Err(io::Error::other("it belongs to Windows Installer"));
        }
        // The longest path that Windows allows, and the longest command line.
        let mut target = vec![0; 32_768];
        let mut arguments = vec![0; 32_768];
        // SAFETY: the buffers are as long as their slices say. The file data is optional.
        unsafe {
            link.GetPath(&mut target, ptr::null_mut(), 0)?;
            link.GetArguments(&mut arguments)?;
        }
        Ok(Shortcut {
            target: PathBuf::from(until_zero(&target)),
            arguments: until_zero(&arguments),
        })
    }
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
    fn two_apps_with_one_name_get_two_files() {
        let menu = tempfile::tempdir().unwrap();
        let first = new_file(menu.path(), "A/B (box)").unwrap();
        assert_eq!(first, menu.path().join("A_B (box).lnk"));
        std::fs::write(&first, "").unwrap();
        let second = new_file(menu.path(), "A/B (box)").unwrap();
        assert_eq!(second, menu.path().join("A_B (box) 2.lnk"));
    }

    #[test]
    fn what_windows_would_change_is_refused() {
        for name in ["%PATH%", "a\" b", "ends\\", "a\nb"] {
            assert!(name.contains(cannot_be_passed), "{name}");
        }
        assert!(!"PC von Jürgen (2)".contains(cannot_be_passed));
    }

    #[test]
    fn a_shortcut_can_be_made_again() {
        let directory = tempfile::tempdir().unwrap();
        let shortcut = directory.path().join("Menu").join("Roamer.lnk");
        for _ in 0..2 {
            make_shortcut(&env::current_exe().unwrap(), "", &shortcut).unwrap();
            assert!(shortcut.is_file());
        }
    }
}
