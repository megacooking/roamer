//! Installs FreeRDP for the current user of a Windows computer. It has no
//! official programs for Windows, so this takes the ones from MSYS2.

use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    thread,
    time::Duration,
};

use sha2::{Digest, Sha256};
use tokio::sync::oneshot;
use ureq::{
    Agent,
    tls::{RootCerts, TlsConfig},
};

/// A line is the SHA-256 of a package, its name, and the files that FreeRDP needs
/// from it. `dev/windows/update-freerdp.py` writes this.
const PACKAGES: &str = include_str!("packages.lock");
const SERVER: &str = "https://repo.msys2.org/mingw/ucrt64/";
/// The folder in every package that has the files.
const PREFIX: &str = "ucrt64/";
/// A copy of [`PACKAGES`] that is written last. So an installation that was
/// interrupted, or is for another version of Roamer, does not count.
const COMPLETE: &str = "packages.lock";

const DOWNLOADS_AT_ONCE: usize = 8;
const ATTEMPTS: usize = 3;
/// Far more than the largest package has.
const MOST_BYTES: u64 = 500_000_000;

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("could not download {0}: {1}")]
    Download(String, ureq::Error),
    #[error("{0} is not the file that was expected, so it was not used")]
    Unexpected(String),
    #[error("could not unpack {0}: {1}")]
    Unpack(String, String),
    #[error("could not remove the old FreeRDP. Close all windows that Roamer shows: {0}")]
    InUse(io::Error),
    #[error("could not write to {0}: {1}")]
    Write(PathBuf, io::Error),
    #[error("this account has no folder for the data of apps")]
    NoPlace,
    #[error("the installation stopped unexpectedly")]
    Stopped,
}

#[derive(Debug, Clone, Copy)]
struct Package<'a> {
    sha256: &'a str,
    name: &'a str,
    files: &'a str,
}

impl<'a> Package<'a> {
    fn parse(line: &'a str) -> Option<Self> {
        let (sha256, rest) = line.split_once(' ')?;
        let (name, files) = rest.split_once(' ')?;
        Some(Self {
            sha256,
            name,
            files,
        })
    }
}

/// Where FreeRDP is, or will be. Other users cannot write there.
pub(super) fn place() -> Option<PathBuf> {
    let directories = directories::ProjectDirs::from("", "", "roamer")?;
    Some(directories.data_local_dir().join("freerdp"))
}

pub(super) fn is_complete(place: &Path) -> bool {
    fs::read(place.join(COMPLETE)).is_ok_and(|found| found == PACKAGES.as_bytes())
}

/// Downloads FreeRDP and puts it into the place where [`FreeRdp`](super::FreeRdp)
/// looks for it. Replaces what is there. `progress` gets the number of finished
/// packages and of all packages.
pub async fn install(
    progress: impl Fn(usize, usize) + Send + Sync + 'static,
) -> Result<(), InstallError> {
    let (done, result) = oneshot::channel();
    // Not a task of tokio, because the program could not end before that is done.
    thread::spawn(move || {
        let installed = place()
            .ok_or(InstallError::NoPlace)
            .and_then(|place| install_into(&place, &progress));
        let _ = done.send(installed);
    });
    result.await.unwrap_or(Err(InstallError::Stopped))
}

fn install_into(
    place: &Path,
    progress: &(impl Fn(usize, usize) + Sync),
) -> Result<(), InstallError> {
    remove(place).map_err(InstallError::InUse)?;
    let cannot_write = |error| InstallError::Write(place.to_owned(), error);
    fs::create_dir_all(place).map_err(cannot_write)?;
    let packages: Vec<Package> = PACKAGES.lines().filter_map(Package::parse).collect();
    let (server, all) = (server(), packages.len());
    let (next, finished) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let work = || {
        while let Some(package) = packages.get(next.fetch_add(1, Relaxed)) {
            let installed = download(&server, package)
                .and_then(|content| unpack(package, &content, place))
                // The others do not need to go on then.
                .inspect_err(|_| next.store(all, Relaxed));
            installed?;
            progress(finished.fetch_add(1, Relaxed) + 1, all);
        }
        Ok(())
    };
    thread::scope(|scope| {
        let workers: Vec<_> = (0..DOWNLOADS_AT_ONCE).map(|_| scope.spawn(work)).collect();
        let mut results = workers.into_iter().map(|worker| worker.join());
        results.try_for_each(|result| result.unwrap_or(Err(InstallError::Stopped)))
    })?;
    fs::write(place.join(COMPLETE), PACKAGES).map_err(cannot_write)
}

fn remove(place: &Path) -> io::Result<()> {
    let gone = |result: io::Result<()>| match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    };
    // First, because removing the rest can fail halfway.
    gone(fs::remove_file(place.join(COMPLETE)))?;
    gone(fs::remove_dir_all(place))
}

fn server() -> Agent {
    let cryptography = rustls::crypto::aws_lc_rs::default_provider();
    let tls = TlsConfig::builder()
        .unversioned_rustls_crypto_provider(Arc::new(cryptography))
        // What Windows trusts, which includes virus scanners that look into HTTPS.
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    let patience = Some(Duration::from_secs(30));
    let config = Agent::config_builder()
        .https_only(true)
        .tls_config(tls)
        .timeout_connect(patience)
        .timeout_per_read(patience);
    config.build().new_agent()
}

fn download(server: &Agent, package: &Package) -> Result<Vec<u8>, InstallError> {
    let get = || {
        let mut response = server.get(format!("{SERVER}{}", package.name)).call()?;
        let body = response.body_mut().with_config().limit(MOST_BYTES);
        body.read_to_vec()
    };
    let mut content = get();
    for _ in 1..ATTEMPTS {
        if content.is_ok() {
            break;
        }
        content = get();
    }
    content.map_err(|error| InstallError::Download(package.name.to_owned(), error))
}

/// Puts the files that are needed into `place`, all beside each other.
fn unpack(package: &Package, content: &[u8], place: &Path) -> Result<(), InstallError> {
    if format!("{:x}", Sha256::digest(content)) != package.sha256 {
        return Err(InstallError::Unexpected(package.name.to_owned()));
    }
    let failed = |reason: String| InstallError::Unpack(package.name.to_owned(), reason);
    let broken = |error: io::Error| failed(error.to_string());
    let mut missing: HashSet<&str> = package.files.split(' ').collect();
    let archive = ruzstd::decoding::StreamingDecoder::new(content);
    let mut archive = tar::Archive::new(archive.map_err(|error| failed(error.to_string()))?);
    for entry in archive.entries().map_err(broken)? {
        let mut entry = entry.map_err(broken)?;
        let path = entry.path().map_err(broken)?.into_owned();
        let file = path.to_str().and_then(|path| path.strip_prefix(PREFIX));
        if !file.is_some_and(|file| missing.remove(file)) {
            continue;
        }
        let to = place.join(path.file_name().unwrap_or_default());
        let copied = fs::File::create(&to).and_then(|mut to| io::copy(&mut entry, &mut to));
        copied.map_err(|error| InstallError::Write(to, error))?;
    }
    match missing.into_iter().next() {
        Some(file) => Err(failed(format!("it has no {file}"))),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A package with `bin/a.dll` and one more file, made with tar and zstd.
    const CONTENT: &[u8] = include_bytes!("test-package.tar.zst");

    fn package<'a>(sha256: &'a str, files: &'a str) -> Package<'a> {
        Package {
            sha256,
            name: "test",
            files,
        }
    }

    #[test]
    fn every_package_is_pinned_and_needed() {
        for line in PACKAGES.lines() {
            let package = Package::parse(line).expect(line);
            assert_eq!(package.sha256.len(), 64, "{line}");
            assert!(package.name.ends_with(".pkg.tar.zst"), "{line}");
        }
        for file in ["bin/sdl-freerdp.exe", "lib/ossl-modules/legacy.dll"] {
            assert!(PACKAGES.contains(file), "{file}");
        }
    }

    #[test]
    fn unpacks_only_what_is_needed_and_only_from_the_right_file() {
        let place = tempfile::tempdir().unwrap();
        let right = format!("{:x}", Sha256::digest(CONTENT));
        let wrong = "0".repeat(64);
        let names = || -> Vec<_> {
            let files = fs::read_dir(place.path()).unwrap();
            files.map(|file| file.unwrap().file_name()).collect()
        };
        let refused = unpack(&package(&wrong, "bin/a.dll"), CONTENT, place.path());
        assert!(matches!(refused, Err(InstallError::Unexpected(_))));
        assert!(names().is_empty());
        unpack(&package(&right, "bin/a.dll"), CONTENT, place.path()).unwrap();
        assert_eq!(names(), ["a.dll"]);
        assert_eq!(fs::read(place.path().join("a.dll")).unwrap(), b"content\n");
        let lacking = unpack(&package(&right, "bin/b.dll"), CONTENT, place.path());
        assert!(matches!(lacking, Err(InstallError::Unpack(..))));
    }

    #[test]
    fn an_unfinished_or_older_installation_does_not_count() {
        let place = tempfile::tempdir().unwrap();
        assert!(!is_complete(place.path()));
        fs::write(place.path().join(COMPLETE), "older").unwrap();
        assert!(!is_complete(place.path()));
        fs::write(place.path().join(COMPLETE), PACKAGES).unwrap();
        assert!(is_complete(place.path()));
        remove(place.path()).unwrap();
        assert!(!place.path().exists());
        remove(place.path()).unwrap();
    }
}
