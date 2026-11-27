use super::{digest, ext, mtime, policy, wait, walk};
use anyhow::Result;
use rusqlite::{Connection, params};
use std::{
    collections::BTreeMap,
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
    let mut db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(20))?;
    db.execute_batch("CREATE TEMP TABLE stage AS SELECT * FROM personal WHERE 0; CREATE UNIQUE INDEX temp.stage_id ON stage(id);")?;
    loop {
        let mut versions = Vec::new();
        for (source, root) in roots {
            let (rev, policy) = policy::saved(&db, source)?;
            versions.push((source.clone(), rev));
            if let Err(e) = scan(&mut db, root, source, &policy.compile()?) {
                eprintln!("Album scan {source}: {e}");
            }
        }
        wait(Instant::now() + Duration::from_secs(300), || {
            for (key, rev) in &versions {
                if policy::revision(&db, key)? != *rev {
                    return Ok(true);
                }
            }
            Ok(false)
        })?;
    }
}
fn scan(
    db: &mut Connection,
    root: &Path,
    source: &str,
    selection: &policy::Selection,
) -> Result<()> {
    let tx = db.transaction()?;
    tx.execute("DELETE FROM stage", [])?;
    let complete = {
        let mut insert = tx.prepare("INSERT OR IGNORE INTO stage VALUES(?,?,?,?,?,?,?)")?;
        walk(root, selection, false, |rel, files| {
            let parent = parent_id(source, rel);
            let mut populated = false;
            for file in files {
                let kind = match (source, ext(file).as_str()) {
                    ("photo", "jpg" | "jpeg" | "png" | "heic" | "heif" | "tif" | "tiff") => "image",
                    (_, "mov" | "mp4") => "clip",
                    ("home" | "misc", "mkv" | "avi" | "m4v" | "mts" | "m2ts" | "webm" | "insv") => {
                        "clip"
                    }
                    _ => continue,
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
    tx.commit()?;
    let tx = db.transaction()?;
    tx.execute("INSERT INTO personal SELECT * FROM stage WHERE true ON CONFLICT(id) DO UPDATE SET stamp=excluded.stamp,kind=excluded.kind WHERE personal.stamp!=excluded.stamp OR personal.kind!=excluded.kind",[])?;
    if complete {
        tx.execute(
            "DELETE FROM personal WHERE source=? AND id NOT IN (SELECT id FROM stage)",
            [source],
        )?;
    }
    tx.commit()?;
    Ok(())
}
