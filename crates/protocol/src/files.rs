//! JSON files in a directory that only this user can read.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Serialize, de::DeserializeOwned};

use crate::identity::{Identity, IdentityError};

/// Whoever changes the files has this one.
const LOCK: &str = "lock";

#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error("could not read or write {path}: {source}")]
    Io { path: String, source: io::Error },
    #[error("other users can open {0}. Run: chmod 700 {0}")]
    NotPrivate(String),
}

/// Several processes can use one directory at the same time.
#[derive(Debug, Clone)]
pub struct PrivateDirectory(PathBuf);

impl PrivateDirectory {
    /// Opens the directory, or makes it. Refuses one that others can open.
    pub fn open(path: &Path) -> Result<Self, FileError> {
        let failed = |source| failed(path, source);
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(path).map_err(failed)?;
        // On Windows a directory in the user's profile is private by default.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(path).map_err(failed)?.permissions().mode();
            if mode & 0o077 != 0 {
                return Err(FileError::NotPrivate(path.display().to_string()));
            }
        }
        Ok(Self(path.to_owned()))
    }

    pub fn identity(&self) -> Result<Identity, IdentityError> {
        // Two processes must not both make one.
        let _lock = self.lock(LOCK).map_err(IdentityError::Directory)?;
        Identity::load_or_create(&self.0)
    }

    /// Reads a file. One that does not exist yet reads as the default.
    pub fn read<T: DeserializeOwned + Default>(&self, name: &str) -> Result<T, FileError> {
        let path = self.0.join(name);
        match fs::read(&path) {
            Ok(json) => serde_json::from_slice(&json).map_err(|error| failed(&path, error.into())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
            Err(error) => Err(failed(&path, error)),
        }
    }

    /// Changes a file. No other process can change it in between.
    pub fn update<T: Serialize + DeserializeOwned + Default, R>(
        &self,
        name: &str,
        change: impl FnOnce(&mut T) -> R,
    ) -> Result<R, FileError> {
        let _lock = self.lock(LOCK)?;
        let mut value = self.read(name)?;
        let result = change(&mut value);
        let path = self.0.join(name);
        let failed = |source| failed(&path, source);
        let json = serde_json::to_vec_pretty(&value).map_err(|error| failed(error.into()))?;
        // A rename replaces the file in one step, so readers never see half of it.
        let new = path.with_extension("new");
        let mut file = private_file().truncate(true).open(&new).map_err(failed)?;
        file.write_all(&json).map_err(failed)?;
        fs::rename(&new, &path).map_err(failed)?;
        Ok(result)
    }

    /// Waits until no other process has this file. Dropping it releases it.
    pub fn lock(&self, name: &str) -> Result<File, FileError> {
        let path = self.0.join(name);
        let failed = |source| failed(&path, source);
        let file = private_file().open(&path).map_err(failed)?;
        file.lock().map_err(failed)?;
        Ok(file)
    }
}

/// The directory already keeps others out. This still holds if its mode changes.
fn private_file() -> OpenOptions {
    let mut options = File::options();
    options.create(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

fn failed(path: &Path, source: io::Error) -> FileError {
    let path = path.display().to_string();
    FileError::Io { path, source }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn new_directories_are_private_and_open_ones_are_refused() {
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join("state");
        PrivateDirectory::open(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
        let refused = PrivateDirectory::open(&path);
        assert!(matches!(refused, Err(FileError::NotPrivate(_))));
    }

    #[test]
    fn changes_at_the_same_time_are_all_kept() {
        let parent = tempfile::tempdir().unwrap();
        let directory = PrivateDirectory::open(&parent.path().join("state")).unwrap();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| directory.update("n.json", |n: &mut u32| *n += 1).unwrap());
            }
        });
        assert_eq!(directory.read::<u32>("n.json").unwrap(), 8);
        let file = parent.path().join("state/n.json");
        assert_eq!(
            fs::metadata(file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn a_damaged_file_is_an_error_and_is_not_replaced() {
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join("state");
        let directory = PrivateDirectory::open(&path).unwrap();
        fs::write(path.join("n.json"), "{").unwrap();
        assert!(directory.update("n.json", |n: &mut u32| *n += 1).is_err());
        assert_eq!(fs::read_to_string(path.join("n.json")).unwrap(), "{");
    }
}
