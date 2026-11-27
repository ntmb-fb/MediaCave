mod albums;
mod films;
pub(crate) mod jellyfin;
mod metadata;
pub(crate) mod policy;
mod subtitles;

use anyhow::{Result, ensure};
use axum::http::StatusCode;
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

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
    ensure!(
        root.is_dir(),
        "Media share is unavailable: {}",
        root.display()
    );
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
    for root in roots.values() {
        ensure!(root.is_dir(), "Media share unavailable: {}", root.display());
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
fn wait(db: &Connection, versions: &[(String, i64)], deadline: Instant) -> Result<()> {
    while Instant::now() < deadline {
        if versions
            .iter()
            .try_fold(false, |changed, (k, v)| -> Result<bool> {
                Ok(changed || policy::revision(db, k)? != *v)
            })?
        {
            break;
        }
        thread::sleep(
            Duration::from_secs(2).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
    Ok(())
}
