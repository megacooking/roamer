//! The calls into Windows that no library offers in a safe form.
#![allow(unsafe_code)]

use std::{
    ffi::OsString,
    io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    ptr, slice,
};

use windows::{
    Win32::{
        Security::Cryptography::{
            CERT_OPEN_STORE_FLAGS, CERT_QUERY_ENCODING_TYPE, CERT_SHA1_HASH_PROP_ID,
            CERT_STORE_PROV_SYSTEM_W, CERT_SYSTEM_STORE_LOCAL_MACHINE, CertCloseStore,
            CertEnumCertificatesInStore, CertGetCertificateContextProperty, CertOpenStore,
        },
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree, CoUninitialize, IPersistFile, STGM_READ,
            },
            RemoteDesktop::{
                WTS_SESSION_INFO_1W, WTSActive, WTSEnumerateSessionsExW, WTSFreeMemoryExW,
                WTSLogoffSession, WTSTypeSessionInfoLevel1,
            },
        },
        UI::Shell::{
            FOLDERID_ProgramFiles, FOLDERID_System, IShellLinkDataList, IShellLinkW,
            KF_FLAG_DEFAULT, SHGetKnownFolderPath, SLDF_HAS_DARWINID, ShellLink,
        },
    },
    core::{GUID, HSTRING, Interface, PCWSTR, PWSTR},
};

use super::account::Account;

/// Someone who is signed in, also if the screen is locked or disconnected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedIn {
    pub session: u32,
    pub account: Account,
    /// It has the screen, here or over Remote Desktop.
    pub active: bool,
}

pub fn signed_in() -> io::Result<Vec<SignedIn>> {
    let (mut level, mut first, mut count) = (1, ptr::null_mut::<WTS_SESSION_INFO_1W>(), 0);
    // SAFETY: the pointers are valid for the call. No handle means this computer.
    unsafe { WTSEnumerateSessionsExW(None, &mut level, 0, &mut first, &mut count) }?;
    if first.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: the call succeeded, so `first` points to `count` entries until they are freed.
    let sessions = unsafe { slice::from_raw_parts(first, count as usize) };
    let people = sessions.iter().filter_map(|session| {
        // SAFETY: each is null or ends with a zero, says the documentation.
        let (user, domain) = unsafe { (text(session.pUserName), text(session.pDomainName)) };
        // Session 0 and the sign-in screen have no user.
        (!user.is_empty()).then_some(SignedIn {
            session: session.SessionId,
            account: Account { domain, user },
            active: session.State == WTSActive,
        })
    });
    let people = people.collect();
    // SAFETY: nothing points into the entries any more.
    unsafe { WTSFreeMemoryExW(WTSTypeSessionInfoLevel1, first.cast(), count) }?;
    Ok(people)
}

/// The certificates in a store of this computer, or only the one with this SHA-1 hash.
pub fn certificates(store: &str, chosen: Option<&[u8]>) -> io::Result<Vec<Vec<u8>>> {
    let store = HSTRING::from(store);
    let flags = CERT_OPEN_STORE_FLAGS(CERT_SYSTEM_STORE_LOCAL_MACHINE);
    // SAFETY: this kind of store has a name that ends with a zero, which lives long enough.
    let store = unsafe {
        let name = Some(store.as_ptr().cast());
        CertOpenStore(
            CERT_STORE_PROV_SYSTEM_W,
            CERT_QUERY_ENCODING_TYPE(0),
            None,
            flags,
            name,
        )
    }?;
    let mut found = Vec::new();
    let mut last = None;
    loop {
        // SAFETY: the store is open. The call frees the last certificate, which nothing
        // uses any more.
        let next = unsafe { CertEnumCertificatesInStore(store, last) };
        // SAFETY: it is null at the end, and valid until the next call otherwise.
        let Some(certificate) = (unsafe { next.as_ref() }) else {
            break;
        };
        let (mut hash, mut length) = ([0; 20], 20);
        // SAFETY: the pointers are valid for the call, and `length` is that of `hash`.
        let has_hash = unsafe {
            let to = Some(hash.as_mut_ptr().cast());
            CertGetCertificateContextProperty(certificate, CERT_SHA1_HASH_PROP_ID, to, &mut length)
        };
        if chosen.is_none_or(|chosen| has_hash.is_ok() && chosen == hash) {
            let length = certificate.cbCertEncoded as usize;
            // SAFETY: the certificate is that long.
            let content = unsafe { slice::from_raw_parts(certificate.pbCertEncoded, length) };
            found.push(content.to_vec());
        }
        last = Some(next.cast_const());
    }
    // SAFETY: nothing uses the store any more.
    unsafe { CertCloseStore(Some(store), 0) }?;
    Ok(found)
}

/// # Safety
/// `text` is null or points to text that ends with a zero.
unsafe fn text(text: PWSTR) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: the caller promises it.
    String::from_utf16_lossy(unsafe { text.as_wide() })
}

/// Signs the user of a session out and waits for it. Ends all of their apps.
pub fn sign_out(session: u32) -> io::Result<()> {
    // SAFETY: takes no pointers. No handle means this computer.
    unsafe { WTSLogoffSession(None, session, true) }?;
    Ok(())
}

pub struct Shortcut {
    pub target: PathBuf,
    pub arguments: String,
}

/// Reads shortcuts. COM belongs to one thread, so this cannot leave it.
pub struct ShortcutReader(#[expect(dead_code, reason = "keeps this on one thread")] *const ());

impl Drop for ShortcutReader {
    fn drop(&mut self) {
        // SAFETY: made only after a successful CoInitializeEx on this thread, and
        // `read` keeps nothing that came from COM.
        unsafe { CoUninitialize() }
    }
}

impl ShortcutReader {
    pub fn new() -> io::Result<Self> {
        // SAFETY: dropping this ends it again, on the same thread.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
        Ok(Self(ptr::null()))
    }

    pub fn read(&self, path: &Path) -> io::Result<Shortcut> {
        // SAFETY: COM is ready on this thread for as long as `self` lives.
        let link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }?;
        let file: IPersistFile = link.cast()?;
        let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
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

fn until_zero(text: &[u16]) -> String {
    let end = text.iter().position(|unit| *unit == 0);
    String::from_utf16_lossy(&text[..end.unwrap_or(text.len())])
}

/// Where Windows has a folder. Not from the environment, because every program of a user
/// can change what an administrator's program of that user finds there.
fn folder(which: &GUID) -> io::Result<PathBuf> {
    // SAFETY: the text ends with a zero, and nothing points to it once it is freed.
    unsafe {
        let path = SHGetKnownFolderPath(which, KF_FLAG_DEFAULT, None)?;
        let folder = OsString::from_wide(path.as_wide());
        CoTaskMemFree(Some(path.0.cast()));
        Ok(folder.into())
    }
}

/// Where only administrators can write.
pub fn program_files() -> io::Result<PathBuf> {
    folder(&FOLDERID_ProgramFiles)
}

/// One of the programs that come with Windows.
pub fn system_program(name: &str) -> io::Result<PathBuf> {
    Ok(folder(&FOLDERID_System)?.join(name))
}

/// Lets only the system, administrators and perhaps one user into a directory.
pub fn restrict(directory: &Path, user: Option<&Account>) -> io::Result<()> {
    // These numbers are the system and the administrators in every language.
    const FULL_CONTROL: [&str; 2] = ["*S-1-5-18:(OI)(CI)F", "*S-1-5-32-544:(OI)(CI)F"];
    let done = std::process::Command::new(system_program("icacls.exe")?)
        .arg(directory)
        .args(["/inheritance:r", "/grant:r"])
        .args(FULL_CONTROL)
        .args(user.map(|user| format!("{user}:(OI)(CI)F")))
        .output()?;
    if done.status.success() {
        return Ok(());
    }
    let what = String::from_utf8_lossy(&done.stderr).trim().to_owned();
    Err(io::Error::other(format!("icacls failed: {what}")))
}
