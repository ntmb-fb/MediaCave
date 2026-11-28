use super::{digest, ext, mtime, policy, wait, walk};
use anyhow::Result;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn id(source: &str, relative: &Path) -> String {
    format!(
        "personal-{}",
        &digest(format!("{}\0{}", source, relative.display()))[..32]
    )
}
fn parent_id(source: &str, path: &Path) -> String {
    if path.as_os_str().is_empty() {
        source.into()
    } else {
        id(source, path)
    }
}
pub(super) fn run(path: &Path, roots: &BTreeMap<String, PathBuf>) -> Result<()> {
    let mut lock_path = path.as_os_str().to_owned();
    lock_path.push(".albums.lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path)?;
    lock.lock()?;
    let mut db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(20))?;
    db.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA cache_size=-512; PRAGMA temp_store=FILE; CREATE TEMP TABLE stage(id TEXT PRIMARY KEY NOT NULL,source TEXT,parent TEXT,path TEXT,title TEXT,kind TEXT,stamp TEXT) WITHOUT ROWID;")?;
    let mut last_digests: HashMap<String, (i64, [u8; 32])> = HashMap::new();
    loop {
        let perf = crate::settings::performance(&db)?;
        let mut versions = Vec::new();
        for (source, root) in roots {
            let (rev, policy) = policy::saved(&db, source)?;
            versions.push((source.clone(), rev));
            if let Err(e) = scan(
                &mut db,
                root,
                source,
                rev,
                &policy.compile()?,
                &mut last_digests,
            ) {
                eprintln!("Album scan {source}: {e}");
            }
        }
        wait(
            Instant::now() + Duration::from_secs(perf.scan_interval_minutes * 60),
            || {
                if crate::settings::performance(&db)?.revision != perf.revision {
                    return Ok(true);
                }
                for (key, rev) in &versions {
                    if policy::revision(&db, key)? != *rev {
                        return Ok(true);
                    }
                }
                Ok(false)
            },
        )?;
    }
}
fn file_kind(source: &str, file: &Path) -> Option<&'static str> {
    match (source, ext(file).as_str()) {
        ("photo", "jpg" | "jpeg" | "png" | "heic" | "heif" | "tif" | "tiff") => Some("image"),
        (_, "mov" | "mp4") => Some("clip"),
        ("home" | "misc", "mkv" | "avi" | "m4v" | "mts" | "m2ts" | "webm" | "insv") => Some("clip"),
        _ => None,
    }
}
fn scan(
    db: &mut Connection,
    root: &Path,
    source: &str,
    rev: i64,
    selection: &policy::Selection,
    last_digests: &mut HashMap<String, (i64, [u8; 32])>,
) -> Result<()> {
    let mut hasher = Sha256::new();
    let complete = walk(root, selection, false, |_rel, files| {
        for file in files {
            let Some(kind) = file_kind(source, file) else {
                continue;
            };
            let m = file.symlink_metadata()?;
            if !m.is_file() {
                continue;
            }
            let path = file.strip_prefix(root)?;
            let Some(path_str) = path.to_str() else {
                continue;
            };
            hasher.update(path_str.as_bytes());
            hasher.update(b"\0");
            hasher.update(kind.as_bytes());
            hasher.update(b"\0");
            hasher.update(m.len().to_le_bytes());
            hasher.update(mtime(&m).to_le_bytes());
            hasher.update(b"\0");
        }
        Ok(())
    })?;
    let tree_digest: [u8; 32] = hasher.finalize().into();
    if complete && last_digests.get(source) == Some(&(rev, tree_digest)) {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute("DELETE FROM stage", [])?;
    let complete = {
        let mut insert = tx.prepare("INSERT OR IGNORE INTO stage VALUES(?,?,?,?,?,?,?)")?;
        walk(root, selection, false, |rel, files| {
            let parent = parent_id(source, rel);
            let mut populated = false;
            for file in files {
                let Some(kind) = file_kind(source, file) else {
                    continue;
                };
                let m = file.symlink_metadata()?;
                if !m.is_file() {
                    continue;
                }
                let path = file.strip_prefix(root)?;
                let stamp = format!("{}-{}", m.len(), mtime(&m));
                insert.execute(params![
                    id(source, path),
                    source,
                    parent,
                    path.to_str(),
                    file.file_name().and_then(|p| p.to_str()),
                    kind,
                    stamp
                ])?;
                populated = true;
            }
            if populated {
                for ancestor in rel.ancestors().take_while(|p| !p.as_os_str().is_empty()) {
                    insert.execute(params![
                        id(source, ancestor),
                        source,
                        parent_id(source, ancestor.parent().unwrap_or(Path::new(""))),
                        ancestor.to_str(),
                        ancestor.file_name().and_then(|v| v.to_str()),
                        "folder",
                        ""
                    ])?;
                }
            }
            Ok(())
        })?
    };
    tx.execute("INSERT INTO personal SELECT * FROM stage WHERE true ON CONFLICT(id) DO UPDATE SET stamp=excluded.stamp,kind=excluded.kind WHERE personal.stamp!=excluded.stamp OR personal.kind!=excluded.kind",[])?;
    if complete {
        tx.execute(
            "DELETE FROM personal WHERE source=? AND NOT EXISTS (SELECT 1 FROM stage WHERE stage.id=personal.id)",
            [source],
        )?;
        last_digests.insert(source.to_owned(), (rev, tree_digest));
    } else {
        last_digests.remove(source);
    }
    tx.execute("DELETE FROM stage", [])?;
    tx.commit()?;
    let _ = db.execute_batch("PRAGMA shrink_memory;");
    Ok(())
}
