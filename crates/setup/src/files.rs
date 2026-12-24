//! Files that may be in use while they are replaced.

use std::{
    env,
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

fn random() -> String {
    format!(".roamer-{:016x}", rand::random::<u64>())
}

/// Whether both exist and have the same content.
pub fn is_same(one: &Path, other: &Path) -> bool {
    let is_same = || -> io::Result<bool> {
        let (mut one, mut other) = (File::open(one)?, File::open(other)?);
        if one.metadata()?.len() != other.metadata()?.len() {
            return Ok(false);
        }
        let (mut a, mut b) = (vec![0; 1 << 20], vec![0; 1 << 20]);
        loop {
            let length = one.read(&mut a)?;
            if length == 0 {
                return Ok(true);
            }
            other.read_exact(&mut b[..length])?;
            if a[..length] != b[..length] {
                return Ok(false);
            }
        }
    };
    is_same().unwrap_or(false)
}

/// Replaces the file in one step, so that nobody ever finds half of it.
pub fn copy(from: &Path, to: &Path) -> io::Result<()> {
    if is_same(from, to) {
        return Ok(());
    }
    let new = to.with_file_name(random());
    let place = || {
        // `fs::copy` on Windows also copies the note that the file is from the internet.
        // The user has said yes to it when this program started.
        io::copy(&mut File::open(from)?, &mut File::create(&new)?)?;
        fs::set_permissions(&new, fs::metadata(from)?.permissions())?;
        File::open(&new)?.sync_all().or_else(|error| {
            // Windows allows this only for files that are open for writing.
            if cfg!(windows) { Ok(()) } else { Err(error) }
        })?;
        fs::rename(&new, to).or_else(|_| {
            take_away(to)?;
            fs::rename(&new, to)
        })
    };
    let placed = place();
    if placed.is_err() {
        let _ = fs::remove_file(&new);
    }
    placed
}

/// Deletes a file, if there is one. Windows does not delete a program that runs, but it
/// lets it move.
pub fn take_away(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) if cfg!(windows) => {
            let away = env::temp_dir().join(random());
            fs::rename(path, away).map_err(|_| error)
        }
        done => done,
    }
}
