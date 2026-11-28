use super::{digest, ext, jellyfin, metadata, mtime, policy, stem, subtitles, wait, walk};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

static EXTRACTOR: Mutex<()> = Mutex::new(());
struct Pending {
    path: PathBuf,
    id: String,
    stamp: String,
    external: Vec<subtitles::Sidecar>,
}
fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn quoted(path: &str) -> String {
    let mut out = String::new();
    for c in serde_json::to_string(path).expect("JSON string").chars() {
        if c >= '\u{7f}' {
            for unit in c.encode_utf16(&mut [0; 2]) {
                write!(out, "\\u{unit:04x}").unwrap();
            }
        } else {
            out.push(c);
        }
    }
    out
}
fn signature(root: &Path, video: &Path, external: &[subtitles::Sidecar]) -> Result<String> {
    let mut stamps = Vec::new();
    for path in std::iter::once(video).chain(external.iter().map(|s| s.path.as_path())) {
        let m = path.metadata()?;
        stamps.push(format!(
            "[{}, {}, {}, {}]",
            quoted(
                path.strip_prefix(root)?
                    .to_str()
                    .context("Non-UTF-8 media path")?
            ),
            m.len(),
            mtime(&m),
            m.ino()
        ));
    }
    Ok(digest(format!("[{}]", stamps.join(", "))))
}

pub(super) fn run(
    db: &mut Connection,
    root: &Path,
    cache: &Path,
    art: &Path,
    source: &str,
    manual: &HashSet<(u64, u64)>,
) -> Result<()> {
    let series = source == "series";
    let table = if series {
        "episode_sources"
    } else {
        "film_sources"
    };
    db.execute_batch(&format!("CREATE TABLE IF NOT EXISTS {table}(path TEXT PRIMARY KEY,id TEXT UNIQUE NOT NULL,stamp TEXT NOT NULL,tracks TEXT,retry REAL DEFAULT 0); CREATE TEMP TABLE IF NOT EXISTS visible(id TEXT PRIMARY KEY);"))?;
    loop {
        let (rev, policy) = policy::saved(db, source)?;
        let selection = policy.compile()?;
        let mut jellyfin_rev = None;
        let remote = if series {
            HashMap::new()
        } else {
            let info = jellyfin::connection(db)?;
            jellyfin_rev = Some(info.revision);
            jellyfin::library(art, info).unwrap_or_else(|e| {
                eprintln!("Jellyfin catalog: {e}");
                HashMap::new()
            })
        };
        let connection_changed = |db: &Connection| -> Result<bool> {
            match jellyfin_rev {
                Some(rev) => Ok(jellyfin::revision(db)? != rev),
                None => Ok(false),
            }
        };
        let mut scan = Scan {
            db,
            root,
            cache,
            table,
            series,
            manual,
            remote,
            shows: HashMap::new(),
            pending: Vec::new(),
            batch: Vec::new(),
        };
        scan.db.execute("DELETE FROM visible", [])?;
        let scanned = walk(root, &selection, true, |dir, files| scan.folder(dir, files));
        scan.flush()?;
        match scanned {
            Ok(true) => {
                let tx = scan
                    .db
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                let hidden = format!(
                    "SELECT s.id FROM {table} s WHERE NOT EXISTS(SELECT 1 FROM visible v WHERE v.id=s.id)"
                );
                for t in ["movies", "film_assets"] {
                    tx.execute(&format!("DELETE FROM {t} WHERE id IN ({hidden})"), [])?;
                }
                if series {
                    tx.execute("DELETE FROM shows WHERE id NOT IN (SELECT DISTINCT json_extract(metadata,'$.series.show_id') FROM movies WHERE json_extract(metadata,'$.series.show_id') IS NOT NULL)",[])?;
                }
                tx.commit()?;
            }
            Ok(false) => eprintln!("{source} scan incomplete. Keeping previous entries."),
            Err(e) => eprintln!("{source} scan incomplete: {e}"),
        }
        let count: i64 = scan
            .db
            .query_row("SELECT count(*) FROM visible", [], |r| r.get(0))?;
        eprintln!(
            "{table} scan: {count} imported, {} pending subtitle checks.",
            scan.pending.len()
        );
        drop(scan.remote);
        drop(scan.shows);
        let deadline = Instant::now() + Duration::from_secs(300);
        for item in std::mem::take(&mut scan.pending) {
            let _guard = EXTRACTOR.lock().unwrap_or_else(|p| p.into_inner());
            if policy::revision(scan.db, source)? != rev
                || connection_changed(scan.db)?
                || Instant::now() >= deadline
            {
                break;
            }
            match prepare(&item, root, cache) {
                Ok(tracks) => {
                    let tx = scan
                        .db
                        .transaction_with_behavior(TransactionBehavior::Immediate)?;
                    tx.execute(
                        &format!("UPDATE {table} SET tracks=?,retry=0 WHERE id=? AND stamp=?"),
                        params![tracks.to_string(), item.id, item.stamp],
                    )?;
                    tx.execute("UPDATE film_assets SET assets=json_set(assets,'$.subtitles',json(?)) WHERE id=?",params![tracks.to_string(),item.id])?;
                    tx.commit()?;
                }
                Err(e) => {
                    eprintln!("Subtitle import {}: {e}", item.path.display());
                    scan.db.execute(
                        &format!("UPDATE {table} SET retry=? WHERE id=?"),
                        params![now() + 3600., item.id],
                    )?;
                }
            }
        }
        wait(deadline, || {
            Ok(policy::revision(scan.db, source)? != rev || connection_changed(scan.db)?)
        })?;
    }
}
fn prepare(item: &Pending, root: &Path, cache: &Path) -> Result<Value> {
    let tracks = subtitles::prepare(&item.path, &item.external, cache, &item.id)?;
    ensure!(
        signature(root, &item.path, &item.external)? == item.stamp,
        "File changed during extraction"
    );
    Ok(tracks)
}
struct Imported {
    path: String,
    id: String,
    stamp: String,
    metadata: String,
    assets: String,
    added_at: i64,
}
struct Scan<'a> {
    batch: Vec<Imported>,
    db: &'a mut Connection,
    root: &'a Path,
    cache: &'a Path,
    table: &'static str,
    series: bool,
    manual: &'a HashSet<(u64, u64)>,
    remote: HashMap<String, Option<std::sync::Arc<jellyfin::Movie>>>,
    shows: HashMap<String, String>,
    pending: Vec<Pending>,
}
impl Scan<'_> {
    fn flush(&mut self) -> Result<()> {
        if self.batch.is_empty() {
            return Ok(());
        }
        let table = self.table;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for row in self.batch.drain(..) {
            if !self.series {
                tx.execute(
                    "INSERT OR IGNORE INTO movie_added(id,added_at) VALUES(?,?)",
                    params![row.id, row.added_at],
                )?;
            }
            tx.execute(&format!("INSERT INTO {table}(path,id,stamp) VALUES(?,?,?) ON CONFLICT(path) DO UPDATE SET stamp=excluded.stamp,tracks=NULL,retry=0 WHERE stamp!=excluded.stamp"),params![row.path,row.id,row.stamp])?;
            tx.execute("INSERT INTO movies(id,metadata) VALUES(?,?) ON CONFLICT(id) DO UPDATE SET metadata=excluded.metadata WHERE metadata!=excluded.metadata",params![row.id,row.metadata])?;
            tx.execute("INSERT INTO film_assets(id,assets) VALUES(?,?) ON CONFLICT(id) DO UPDATE SET assets=excluded.assets WHERE assets!=excluded.assets",params![row.id,row.assets])?;
            tx.execute("INSERT INTO visible VALUES(?)", [row.id])?;
        }
        tx.commit()?;
        Ok(())
    }
    fn folder(&mut self, dir: &Path, files: &[PathBuf]) -> Result<()> {
        let mut by_name = BTreeMap::new();
        for p in files {
            by_name.insert(
                p.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_lowercase(),
                p,
            );
        }
        let videos: Vec<_> = by_name
            .values()
            .copied()
            .filter(|p| matches!(ext(p).as_str(), "mkv" | "mp4" | "m4v" | "webm"))
            .collect();
        if videos.is_empty() {
            return Ok(());
        }
        let mut subs = files.to_vec();
        let mut visited = HashSet::new();
        for sub in ["Subs", "subs", "Subtitles", "subtitles"] {
            let path = self.root.join(dir).join(sub);
            if let Ok(m) = path.symlink_metadata()
                && m.is_dir()
                && visited.insert((m.dev(), m.ino()))
            {
                match fs::read_dir(&path) {
                    Ok(entries) => subs.extend(
                        entries
                            .flatten()
                            .filter(|e| e.file_type().is_ok_and(|f| f.is_file()))
                            .map(|e| e.path()),
                    ),
                    Err(e) => eprintln!("Read subtitles in {}: {e}", path.display()),
                }
            }
        }
        subs.sort_unstable();
        subs.dedup();
        let single = videos.len() == 1;
        for video in videos {
            let m = video.metadata()?;
            if m.len() == 0 || self.manual.contains(&(m.dev(), m.ino())) {
                continue;
            }
            let name = stem(video).to_lowercase();
            let nfo = by_name
                .get(&format!("{name}.nfo"))
                .or_else(|| single.then(|| by_name.get("movie.nfo")).flatten());
            let poster = ["-poster.jpg", "-thumb.jpg", ".jpg", "-poster.png"]
                .iter()
                .find_map(|s| by_name.get(&format!("{name}{s}")))
                .or_else(|| {
                    single
                        .then(|| {
                            ["poster.jpg", "poster.png", "folder.jpg"]
                                .iter()
                                .find_map(|k| by_name.get(*k))
                        })
                        .flatten()
                });
            let backdrop = [
                "-fanart.jpg",
                "-backdrop.jpg",
                "-fanart.png",
                "-backdrop.png",
            ]
            .iter()
            .find_map(|suffix| by_name.get(&format!("{name}{suffix}")))
            .or_else(|| {
                single
                    .then(|| {
                        ["fanart.jpg", "backdrop.jpg", "fanart.png", "backdrop.png"]
                            .iter()
                            .find_map(|name| by_name.get(*name))
                    })
                    .flatten()
            });
            let nfo = nfo.and_then(|p| metadata::nfo(p));
            let doc = nfo
                .as_deref()
                .and_then(|n| roxmltree::Document::parse(n).ok());
            let relative = video.strip_prefix(self.root)?;
            let mut episode = None;
            if self.series {
                let Some(mut e) = metadata::episode(relative, doc.as_ref()) else {
                    continue;
                };
                self.show(relative, &mut e)?;
                episode = Some(e);
            }
            let external = subtitles::sidecars(video, &subs, single, self.series);
            let stamp = signature(self.root, video, &external)?;
            let path = relative.to_str().context("Non-UTF-8 media path")?;
            let table = self.table;
            let prior = self
                .db
                .query_row(
                    &format!("SELECT id,stamp,tracks,retry FROM {table} WHERE path=?"),
                    [path],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, f64>(3)?,
                        ))
                    },
                )
                .optional()?;
            let mut tracks = None;
            let mut retry = 0.;
            let added_at = if prior.is_some() {
                m.mtime()
            } else {
                now() as i64
            };
            let id = if let Some((id, old, data, after)) = prior {
                if old == stamp {
                    retry = after;
                    tracks = data
                        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                        .filter(|v| {
                            v.as_object().is_some_and(|map| {
                                map.values().all(|t| {
                                    t["file"]
                                        .as_str()
                                        .is_some_and(|p| self.cache.join(p).is_file())
                                })
                            })
                        });
                }
                id
            } else {
                format!(
                    "{}-{}",
                    if self.series { "episode" } else { "film" },
                    Uuid::new_v4().simple()
                )
            };
            let matched = self.remote.get(path).and_then(Option::as_ref);
            let mut details =
                metadata::metadata(video, doc.as_ref(), &id, matched.map(|m| &m.info));
            let mut assets = json!({"video":path,"poster":poster.and_then(|p|p.strip_prefix(self.root).ok()),"subtitles":tracks.clone().unwrap_or_else(||json!({}))});
            if let Some(backdrop) = backdrop {
                assets["backdrop"] = json!(backdrop.strip_prefix(self.root)?);
            }
            if let Some(m) = matched.filter(|m| jellyfin::valid_id(&m.id)) {
                if poster.is_none()
                    && let Some(tag) = &m.tag
                {
                    assets["jellyfin_id"] = json!(m.id);
                    assets["jellyfin_tag"] = json!(&digest(tag)[..24]);
                }
                if backdrop.is_none()
                    && let Some(tag) = &m.backdrop_tag
                {
                    assets["jellyfin_id"] = json!(m.id);
                    assets["jellyfin_backdrop_tag"] = json!(&digest(tag)[..24]);
                }
            }
            if let Some(e) = episode {
                details["series"] = e;
                assets["series"] = json!(true);
                assets["sidecars"] = json!({});
                for s in &external {
                    assets["sidecars"][&s.key] =
                        json!({"label":s.label,"file":s.path.strip_prefix(self.root)?});
                }
            }
            self.batch.push(Imported {
                path: path.into(),
                id: id.clone(),
                stamp: stamp.clone(),
                metadata: details.to_string(),
                assets: assets.to_string(),
                added_at,
            });
            if self.batch.len() >= 64 {
                self.flush()?;
            }
            if tracks.is_none() && retry <= now() {
                self.pending.push(Pending {
                    path: video.to_owned(),
                    id,
                    stamp,
                    external,
                });
            }
        }
        Ok(())
    }
    fn show(&mut self, relative: &Path, episode: &mut Value) -> Result<()> {
        let id = episode["show_id"].as_str().context("Missing show ID")?;
        if !self.shows.contains_key(id) {
            let dir = self
                .root
                .join(relative.iter().next().context("Missing show folder")?);
            let nfo = metadata::nfo(&dir.join("tvshow.nfo"));
            let doc = nfo
                .as_deref()
                .and_then(|s| roxmltree::Document::parse(s).ok());
            let mut info = metadata::metadata(&dir, doc.as_ref(), id, None);
            if nfo.is_none() {
                info["title"] = episode["show"].clone();
            }
            let poster = ["poster.jpg", "poster.png"]
                .iter()
                .map(|f| dir.join(f))
                .find(|p| p.symlink_metadata().is_ok_and(|m| m.is_file()));
            self.db.execute("INSERT INTO shows(id,metadata,poster) VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET metadata=excluded.metadata,poster=excluded.poster WHERE metadata!=excluded.metadata OR poster IS NOT excluded.poster",params![id,info.to_string(),poster.as_ref().and_then(|p|p.strip_prefix(self.root).ok()?.to_str())])?;
            self.shows.insert(
                id.to_owned(),
                info["title"].as_str().unwrap_or_default().to_owned(),
            );
        }
        episode["show"] = json!(self.shows[id]);
        Ok(())
    }
}
