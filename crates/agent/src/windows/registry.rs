//! Remote Desktop's settings, and the list of programs that may be a RemoteApp.
//!
//! This only ever writes keys that start with [`PREFIX`]. It never sets
//! `fAllowUnlistedRemotePrograms`, which would allow every program.

use std::path::PathBuf;

use roamer_protocol::message::{App, AppId};
use windows_registry::{Key, LOCAL_MACHINE, Result};

use super::start_menu::Launcher;

const ALLOW_LIST: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Terminal Server\TSAppAllowList\Applications";
const SERVER: &str = r"SYSTEM\CurrentControlSet\Control\Terminal Server";
const LISTENER: &str = r"SYSTEM\CurrentControlSet\Control\Terminal Server\WinStations\RDP-Tcp";
const POLICY: &str = r"SOFTWARE\Policies\Microsoft\Windows NT\Terminal Services";
const PREFIX: &str = "roamer-";

// The values of CommandLineSetting.
const NO_ARGUMENTS: u32 = 0;
const FIXED_ARGUMENTS: u32 = 2;

/// The name of an app in the allow list.
pub fn alias(app: &AppId) -> String {
    format!("{PREFIX}{app}")
}

pub fn publish(launcher: &Launcher) -> Result<()> {
    let key = LOCAL_MACHINE.create(format!(r"{ALLOW_LIST}\{}", alias(&launcher.app.id)))?;
    key.set_string("Name", &launcher.app.name)?;
    key.set_string("Path", launcher.program.to_string_lossy())?;
    // Windows adds the arguments itself. A client can never choose them.
    key.set_string("RequiredCommandLine", &launcher.arguments)?;
    let setting = if launcher.arguments.is_empty() {
        NO_ARGUMENTS
    } else {
        FIXED_ARGUMENTS
    };
    key.set_u32("CommandLineSetting", setting)
}

/// Does nothing if the app is not in the list.
pub fn unpublish(app: &AppId) -> Result<()> {
    let list = LOCAL_MACHINE.options().read().write().open(ALLOW_LIST);
    let Ok(list) = list else { return Ok(()) };
    let alias = alias(app);
    if list.open(&alias).is_err() {
        return Ok(());
    }
    list.remove_tree(&alias)
}

/// The apps that Roamer has put into the list.
pub fn published() -> Vec<Launcher> {
    let Ok(list) = LOCAL_MACHINE.open(ALLOW_LIST) else {
        return Vec::new();
    };
    let Ok(names) = list.keys() else {
        return Vec::new();
    };
    let read = |alias: String| {
        let id = AppId::try_from(alias.strip_prefix(PREFIX)?.to_owned()).ok()?;
        let key = list.open(&alias).ok()?;
        Some(Launcher {
            app: App {
                id,
                name: key.get_string("Name").ok()?,
            },
            program: PathBuf::from(key.get_string("Path").ok()?),
            arguments: key.get_string("RequiredCommandLine").unwrap_or_default(),
        })
    };
    names.filter_map(read).collect()
}

fn number(key: &str, name: &str) -> Option<u32> {
    LOCAL_MACHINE.open(key).ok()?.get_u32(name).ok()
}

/// Whether Remote Desktop is turned on. A policy wins over the setting.
pub fn remote_desktop_is_on() -> bool {
    let denied = |key| number(key, "fDenyTSConnections");
    denied(POLICY).or_else(|| denied(SERVER)) == Some(0)
}

/// Whether this edition of Windows lets others in. Those for homes do not.
pub fn has_remote_desktop() -> bool {
    let about = LOCAL_MACHINE.open(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let edition = about.and_then(|key| key.get_string("EditionID"));
    // Core, CoreN, CoreSingleLanguage and CoreCountrySpecific.
    !edition.is_ok_and(|edition| edition.starts_with("Core"))
}

/// The switch in Settings > System > Remote Desktop, without the rules of the firewall.
/// The agent connects from this computer, so nobody else has to reach Remote Desktop.
pub fn turn_remote_desktop(on: bool) -> Result<()> {
    LOCAL_MACHINE
        .create(SERVER)?
        .set_u32("fDenyTSConnections", u32::from(!on))
}

/// Somebody has allowed every program. Roamer does not need that.
pub fn allows_unlisted_programs() -> bool {
    number(POLICY, "fAllowUnlistedRemotePrograms") == Some(1)
}

pub fn remote_desktop_port() -> u16 {
    let port = number(LISTENER, "PortNumber");
    port.and_then(|port| port.try_into().ok()).unwrap_or(3389)
}

/// The SHA-1 hash of the certificate that an administrator has chosen, if any.
pub fn chosen_certificate() -> Option<Vec<u8>> {
    let listener: Key = LOCAL_MACHINE.open(LISTENER).ok()?;
    let hash = listener.get_bytes("SSLCertificateSHA1Hash").ok()?;
    hash.iter().any(|byte| *byte != 0).then_some(hash)
}
