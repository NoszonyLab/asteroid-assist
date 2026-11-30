//! The sign-in, kept in a file of the user.

use std::{
    fs, io,
    io::Write as _,
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::PathBuf,
};

use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Credentials {
    pub host: String,
    pub port: u16,
    #[cfg(test)]
    #[serde(default)]
    pub plain: bool,
    /// Goes with the refresh token for good, also when the watch has another
    /// address by then.
    pub client_id: String,
    pub refresh_token: String,
    pub user: String,
}

// Never the token, also not by accident.
impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Credentials for {}", self.host)
    }
}

pub struct Store(PathBuf);

impl Store {
    pub fn new(directory: PathBuf) -> Self {
        Self(directory.join("auth.json"))
    }

    pub fn load(&self) -> io::Result<Option<Credentials>> {
        match fs::read(&self.0) {
            Ok(data) => Ok(Some(serde_json::from_slice(&data).map_err(|_| {
                // The message of serde could quote the file.
                io::Error::new(io::ErrorKind::InvalidData, "the sign-in cannot be read")
            })?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn save(&self, credentials: &Credentials) -> io::Result<()> {
        let directory = self.0.parent().ok_or(io::ErrorKind::NotFound)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)?;
        let temporary = self.0.with_extension("new");
        // A leftover could have been opened with other rights.
        match fs::remove_file(&temporary) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&serde_json::to_vec(credentials)?)?;
        file.sync_all()?;
        fs::rename(&temporary, &self.0)?;
        fs::File::open(directory)?.sync_all()
    }

    pub fn delete(&self) -> io::Result<()> {
        match fs::remove_file(&self.0) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
pub mod tests {
    use std::{
        os::unix::fs::PermissionsExt as _,
        sync::atomic::{AtomicU32, Ordering},
    };

    use super::*;

    /// A directory of its own for every test, below cargo's.
    pub fn directory() -> PathBuf {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "assistd-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        );
        std::env::temp_dir().join(name)
    }

    #[test]
    fn kept_for_the_user_only_and_deleted() {
        let directory = directory();
        let store = Store::new(directory.clone());
        assert!(store.load().unwrap().is_none());
        let credentials = Credentials {
            host: "home.example".into(),
            port: 443,
            plain: false,
            client_id: "http://192.0.2.1:1/".into(),
            refresh_token: "secret".into(),
            user: "Someone".into(),
        };
        for _ in 0..2 {
            store.save(&credentials).unwrap();
        }
        let mode = |path: PathBuf| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(directory.clone()), 0o700);
        assert_eq!(mode(directory.join("auth.json")), 0o600);
        assert!(store.load().unwrap() == Some(credentials.clone()));
        assert!(!format!("{credentials:?}").contains("secret"));
        fs::write(directory.join("auth.json"), "{\"refresh_token\": \"secret").unwrap();
        assert!(!store.load().unwrap_err().to_string().contains("secret"));
        store.delete().unwrap();
        store.delete().unwrap();
        assert!(store.load().unwrap().is_none());
    }
}
