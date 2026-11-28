mod albums;
mod films;
pub(crate) mod jellyfin;
mod metadata;
pub(crate) mod policy;
mod subtitles;

use anyhow::Result;
use axum::http::StatusCode;
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Condvar, LazyLock, Mutex},
    thread,
    time::{Duration, Instant},
};

static SETTINGS_EPOCH: LazyLock<(Mutex<u64>, Condvar)> =
    LazyLock::new(|| (Mutex::new(0), Condvar::new()));

pub fn notify_settings_changed() {
    let (lock, cvar) = &*SETTINGS_EPOCH;
    let mut epoch = lock.lock().unwrap_or_else(|e| e.into_inner());
    *epoch = epoch.wrapping_add(1);
    cvar.notify_all();
}

pub fn resolve(root: &Path, relative: &Path) -> Result<PathBuf, StatusCode> {
    let root = root.canonicalize().map_err(|_| StatusCode::NOT_FOUND)?;
    let path = root
        .join(relative)
        .canonicalize()
        .map_err(|_| StatusCode::NOT_FOUND)?;
    if relative.is_absolute() || !path.starts_with(&root) {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(path)
}
fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes.as_ref()))
}
fn ext(p: &Path) -> String {
    p.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}
fn stem(p: &Path) -> String {
    p.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
fn mtime(m: &fs::Metadata) -> i128 {
    i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec())
}
fn walk(
    root: &Path,
    selection: &policy::Selection,
    video: bool,
    mut folder: impl FnMut(&Path, &[PathBuf]) -> Result<()>,
) -> Result<bool> {
    let mut todo = vec![PathBuf::new()];
    let mut complete = true;
    while let Some(rel) = todo.pop() {
        let mut files = Vec::new();
        let mut dirs = Vec::new();
        let directory = root.join(&rel);
        let listing = (|| -> std::io::Result<()> {
            for entry in fs::read_dir(&directory)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    continue;
                };
                let ty = entry.file_type()?;
                if ty.is_dir() {
                    let child = rel.join(name);
                    if !policy::skip_dir(name, video) && selection.descend(&child.to_string_lossy())
                    {
                        dirs.push(child);
                    }
                } else if ty.is_file()
                    && !name.starts_with(['.', '@'])
                    && (video || !name.starts_with('#'))
                {
                    files.push(entry.path());
                }
            }
            Ok(())
        })();
        if let Err(error) = listing {
            eprintln!("Read directory {}: {error}", directory.display());
            complete = false;
        }
        dirs.sort_unstable();
        todo.extend(dirs.into_iter().rev());
        if selection.includes(&rel.to_string_lossy()) {
            files.sort_unstable();
            if let Err(error) = folder(&rel, &files) {
                if error.downcast_ref::<std::io::Error>().is_none() {
                    return Err(error);
                }
                eprintln!("Scan directory {}: {error}", directory.display());
                complete = false;
            }
        }
    }
    Ok(complete)
}
pub fn start(
    root: &Path,
    db: &Path,
    captions: &Path,
    manual: &[&PathBuf],
    source: &str,
) -> Result<()> {
    fs::create_dir_all(captions)?;
    let mut ignore = HashSet::new();
    for path in manual {
        let m = path.metadata()?;
        ignore.insert((m.dev(), m.ino()));
    }
    let (root, db, cache, source) = (
        root.to_owned(),
        db.to_owned(),
        captions.to_owned(),
        source.to_owned(),
    );
    thread::Builder::new()
        .name(format!("import-{source}"))
        .spawn(move || {
            let lock_suffix = if source == "series" {
                ".series.lock"
            } else {
                ".import.lock"
            };
            let mut lock_name = db.as_os_str().to_owned();
            lock_name.push(lock_suffix);
            loop {
                let result = (|| -> Result<()> {
                    let lock = fs::OpenOptions::new()
                        .create(true)
                        .truncate(false)
                        .write(true)
                        .open(&lock_name)?;
                    lock.lock()?;
                    let mut conn = Connection::open(&db)?;
                    conn.busy_timeout(Duration::from_secs(15))?;
                    conn.execute_batch(
                        "PRAGMA synchronous=NORMAL; PRAGMA cache_size=-512; PRAGMA temp_store=FILE;",
                    )?;
                    films::run(
                        &mut conn,
                        &root,
                        &cache,
                        &db.with_extension("artwork"),
                        &source,
                        &ignore,
                    )
                })();
                eprintln!("{source} import stopped: {result:?}");
                thread::sleep(Duration::from_secs(60));
            }
        })?;
    Ok(())
}
pub fn start_personal(roots: &BTreeMap<String, PathBuf>, db: &Path) -> Result<()> {
    if roots.is_empty() {
        return Ok(());
    }
    let roots = roots.clone();
    let db = db.to_owned();
    thread::Builder::new()
        .name("import-albums".into())
        .spawn(move || {
            loop {
                if let Err(e) = albums::run(&db, &roots) {
                    eprintln!("Album import: {e}");
                }
                thread::sleep(Duration::from_secs(60));
            }
        })?;
    Ok(())
}
fn wait(deadline: Instant, mut changed: impl FnMut() -> Result<bool>) -> Result<()> {
    let (lock, cvar) = &*SETTINGS_EPOCH;
    loop {
        let epoch = *lock.lock().unwrap_or_else(|e| e.into_inner());
        if changed()? {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let (_guard, _) = cvar
            .wait_timeout_while(guard, remaining, |e| *e == epoch)
            .unwrap_or_else(|e| e.into_inner());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn settings_notification_wakes_wait_immediately() {
        let flagged = std::sync::Arc::new(AtomicBool::new(false));
        let worker_flag = flagged.clone();
        let start = Instant::now();
        let handle = thread::spawn(move || {
            wait(Instant::now() + Duration::from_secs(10), || {
                Ok(worker_flag.load(Ordering::Acquire))
            })
            .unwrap();
        });
        thread::sleep(Duration::from_millis(50));
        flagged.store(true, Ordering::Release);
        notify_settings_changed();
        handle.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
