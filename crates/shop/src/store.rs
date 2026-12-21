//! Small JSON state files (library index, inbox state, render queue, AWS ledger), written
//! atomically (temp file + rename) and changed under an exclusive lock, so the watcher, its render
//! thread and a CLI `import` can share them (docs/shop-design.md §4.5: JSON, not SQLite).

use std::fs::{File, OpenOptions};
use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::config::Home;

/// Held while a state file is read-modified-written.
pub struct Lock(File);

impl Lock {
    pub fn take(home: &Home) -> Result<Lock> {
        std::fs::create_dir_all(&home.state)?;
        let f = OpenOptions::new().create(true).truncate(false).write(true).open(home.file(".lock"))?;
        f.lock().context("locking the shop state")?;
        Ok(Lock(f))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub fn read<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match std::fs::read(path) {
        Ok(b) => serde_json::from_slice(&b).with_context(|| format!("parsing {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub fn write<T: Serialize>(path: &Path, v: &T) -> Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
    std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
}

/// Read, change and write `name` under the lock.
pub fn update<T: Serialize + DeserializeOwned + Default, R>(home: &Home, name: &str, f: impl FnOnce(&mut T) -> R) -> Result<R> {
    let _l = Lock::take(home)?;
    let path = home.file(name);
    let mut v: T = read(&path)?;
    let r = f(&mut v);
    write(&path, &v)?;
    Ok(r)
}

/// Read `name` under the lock.
pub fn load<T: DeserializeOwned + Default>(home: &Home, name: &str) -> Result<T> {
    let _l = Lock::take(home)?;
    read(&home.file(name))
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
