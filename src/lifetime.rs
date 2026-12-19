//! How long a server runs, and how the program that uses it finds it.
//!
//! One server runs per home folder. It holds a lock on `server.lock` there
//! for as long as it runs, and writes where it listens to `running.json`
//! (its port, its process and which binary it is). The Server Key stays in
//! `config.json`: it is never on a command line or in this note.
//!
//! A server started as a program's helper (`--stop-with-parent`) stops when
//! that program ends.

use std::fs::File;
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::Home;

pub const LOCK_FILE: &str = "server.lock";
const RUNNING_FILE: &str = "running.json";
/// The exit code of a server that found another one running for its home.
pub const ALREADY_RUNNING: i32 = 3;

/// What a running server says of itself in `running.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Running {
    pub pid: u32,
    pub port: u16,
    /// The binary that runs, so that an app that bundles the server can tell
    /// an older server and start its own.
    pub binary: Binary,
}

/// Which binary a server is: where it is, and its size and time, which
/// change when an update replaces it in place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binary {
    pub path: String,
    pub bytes: u64,
    pub modified: u64,
}

impl Binary {
    /// The binary of this process.
    fn this() -> Option<Self> {
        let path = std::env::current_exe().ok()?;
        let metadata = std::fs::metadata(&path).ok()?;
        let modified = metadata
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_secs();
        Some(Self {
            path: path.to_string_lossy().into_owned(),
            bytes: metadata.len(),
            modified,
        })
    }
}

/// Takes the home's lock for as long as this process runs. `None` when
/// another server holds it.
pub fn lock(home: &Home) -> Result<Option<File>> {
    std::fs::create_dir_all(home.file("")).context("cannot create the server's folder")?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.file(LOCK_FILE))
        .context("cannot open the server's lock")?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => {
            Err(error).context("cannot take the server's lock")
        }
    }
}

/// Says where this server listens, for the program that looks for it.
pub fn note_running(home: &Home, port: u16) {
    let Some(binary) = Binary::this() else {
        return;
    };
    let running = Running {
        pid: std::process::id(),
        port,
        binary,
    };
    if let Err(error) = home.write(RUNNING_FILE, &running) {
        log::warn!("where the server runs could not be noted: {error:#}");
    }
}

/// Ends the process, after taking back the note of where it runs.
pub fn exit(home: &Home) -> ! {
    let _ = home.remove(RUNNING_FILE);
    std::process::exit(0)
}

/// Watches the standard input of a server started as a program's helper:
/// the program holds it open for as long as it runs, and the operating
/// system closes it however the program ends. Then the server stops.
pub fn stop_with_parent(home: Home) {
    std::thread::spawn(move || {
        use std::io::Read;
        let mut ignored = [0u8; 64];
        loop {
            match std::io::stdin().read(&mut ignored) {
                Ok(read) if read > 0 => {}
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                _ => break,
            }
        }
        exit(&home);
    });
}

/// Stops the server that runs for `home`, and waits until it is gone. For
/// an uninstaller, and for a person: `servemate stop`.
pub async fn stop_running(home: &Home) -> Result<()> {
    if lock(home)?.is_some() {
        println!("No server runs for this folder.");
        return Ok(());
    }
    let running: Running = home
        .read(RUNNING_FILE)?
        .context("a server runs, but it has not said where yet")?;
    // Stopping takes the Server Key, which only this folder's owner can read.
    let config: crate::config::Config = home
        .read("config.json")?
        .context("the server's settings are missing")?;
    let address = format!("http://127.0.0.1:{}/v1/stop", running.port);
    reqwest::Client::builder()
        .no_proxy()
        .build()?
        .post(&address)
        .bearer_auth(&config.key)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .context("the server did not answer")?
        .error_for_status()?;
    for _ in 0..50 {
        if lock(home)?.is_some() {
            println!("The server stopped.");
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    anyhow::bail!("the server did not stop in time")
}

/// Whether `path` holds a running server's lock, for tests.
#[cfg(test)]
fn locked(path: &std::path::Path) -> bool {
    lock(&Home::at(path)).unwrap().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_server_runs_per_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        let first = lock(&home)
            .unwrap()
            .expect("the first server gets the lock");
        assert!(locked(dir.path()));
        assert!(lock(&home).unwrap().is_none());
        // A program another test starts can hold the file open for a moment
        // after it closes here, so the lock is let go first.
        first.unlock().unwrap();
        drop(first);
        assert!(!locked(dir.path()));
    }

    #[test]
    fn a_running_server_says_where_it_listens_and_which_binary_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        note_running(&home, 50123);
        let running: Running = home.read(RUNNING_FILE).unwrap().unwrap();
        assert_eq!(running.port, 50123);
        assert_eq!(running.pid, std::process::id());
        assert_eq!(Some(running.binary), Binary::this());
        // No secret is in the note.
        let note = std::fs::read_to_string(home.file(RUNNING_FILE)).unwrap();
        assert!(!note.contains("tms_"));
    }
}
