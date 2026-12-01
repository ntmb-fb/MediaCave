use super::{digest, ext, metadata, mtime, policy, stem, subtitles, tmdb, wait, walk};
use anyhow::{Context, Result};
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

type PriorRow = (String, String, Option<String>);

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn feed_stat(hasher: &mut Sha256, path: Option<&Path>) {
    match path.and_then(|p| p.symlink_metadata().ok()) {
        Some(m) if m.is_file() => {
            hasher.update([1]);
            hasher.update(m.len().to_le_bytes());
            hasher.update(mtime(&m).to_le_bytes());
        }
        _ => hasher.update([0]),
    }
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
    let mut clean: HashMap<String, [u8; 16]> = HashMap::new();
    let mut sidecars_done: HashMap<String, (String, Value)> = HashMap::new();
    let mut last_state: Option<(i64, i64)> = None;
    loop {
        let (rev, policy) = policy::saved(db, source)?;
        let perf = crate::settings::performance(db)?;
        let selection = policy.compile()?;
        let (tmdb_key, tmdb_rev) = crate::connections::tmdb_config(db)?;
        let state = (rev, tmdb_rev);
        if last_state != Some(state) {
            clean.clear();
            clean.shrink_to_fit();
            sidecars_done.clear();
            sidecars_done.shrink_to_fit();
            last_state = Some(state);
        }
        let prior = {
            let mut stmt = db.prepare(&format!("SELECT path,id,stamp,tracks FROM {table}"))?;
            stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    (
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ),
                ))
            })?
            .collect::<rusqlite::Result<HashMap<String, PriorRow>>>()?
        };
        let mut scan = Scan {
            db,
            root,
            cache,
            table,
            series,
            manual,
            tmdb_key,
            prior,
            clean: &mut clean,
            sidecars_done: &mut sidecars_done,
            shows: HashMap::new(),
            batch: Vec::new(),
            unchanged_visible: Vec::new(),
            pending_clean: Vec::new(),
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
        eprintln!("{table} scan: {count} imported.");
        drop(scan);
        let _ = db.execute_batch("DELETE FROM visible; PRAGMA shrink_memory;");
        let deadline = Instant::now() + Duration::from_secs(perf.scan_interval_minutes * 60);
        wait(deadline, || {
            Ok(policy::revision(db, source)? != rev
                || crate::connections::tmdb_revision(db)? != tmdb_rev
                || crate::settings::performance(db)?.revision != perf.revision)
        })?;
    }
}

struct Imported {
    path: String,
    id: String,
    stamp: String,
    tracks: String,
    metadata: String,
    assets: String,
    added_at: i64,
}
struct Scan<'a> {
    batch: Vec<Imported>,
    unchanged_visible: Vec<String>,
    pending_clean: Vec<(String, [u8; 16])>,
    db: &'a mut Connection,
    root: &'a Path,
    cache: &'a Path,
    table: &'static str,
    series: bool,
    manual: &'a HashSet<(u64, u64)>,
    tmdb_key: String,
    prior: HashMap<String, PriorRow>,
    clean: &'a mut HashMap<String, [u8; 16]>,
    sidecars_done: &'a mut HashMap<String, (String, Value)>,
    shows: HashMap<String, String>,
}
impl Scan<'_> {
    fn flush(&mut self) -> Result<()> {
        if self.batch.is_empty() && self.unchanged_visible.is_empty() {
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
            tx.execute(
                &format!(
                    "INSERT INTO {table}(path,id,stamp,tracks,retry) VALUES(?,?,?,?,0)
                     ON CONFLICT(path) DO UPDATE SET stamp=excluded.stamp,tracks=excluded.tracks,retry=0
                     WHERE stamp!=excluded.stamp OR tracks IS NOT excluded.tracks"
                ),
                params![row.path, row.id, row.stamp, row.tracks],
            )?;
            tx.execute("INSERT INTO movies(id,metadata) VALUES(?,?) ON CONFLICT(id) DO UPDATE SET metadata=excluded.metadata WHERE metadata!=excluded.metadata",params![row.id,row.metadata])?;
            tx.execute("INSERT INTO film_assets(id,assets) VALUES(?,?) ON CONFLICT(id) DO UPDATE SET assets=excluded.assets WHERE assets!=excluded.assets",params![row.id,row.assets])?;
            tx.execute("INSERT INTO visible VALUES(?)", [row.id])?;
        }
        if !self.unchanged_visible.is_empty() {
            let mut insert_visible = tx.prepare("INSERT INTO visible VALUES(?)")?;
            for id in self.unchanged_visible.drain(..) {
                insert_visible.execute([id])?;
            }
        }
        tx.commit()?;
        for (path, fingerprint) in self.pending_clean.drain(..) {
            self.clean.insert(path, fingerprint);
        }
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
            let nfo_path = by_name
                .get(&format!("{name}.nfo"))
                .or_else(|| single.then(|| by_name.get("movie.nfo")).flatten())
                .copied()
                .map(PathBuf::as_path);
            let poster = [
                "-poster.jpg",
                "-poster.jpeg",
                "-poster.png",
                "-thumb.jpg",
                "-thumb.jpeg",
                "-thumb.png",
                "-cover.jpg",
                "-cover.png",
                ".jpg",
                ".jpeg",
                ".png",
            ]
            .iter()
            .find_map(|s| by_name.get(&format!("{name}{s}")))
            .or_else(|| {
                [
                    "poster.jpg",
                    "poster.jpeg",
                    "poster.png",
                    "folder.jpg",
                    "folder.jpeg",
                    "folder.png",
                    "cover.jpg",
                    "cover.jpeg",
                    "cover.png",
                    "movie.jpg",
                    "movie.png",
                    "default.jpg",
                ]
                .iter()
                .find_map(|k| by_name.get(*k))
            });
            let backdrop = [
                "-fanart.jpg",
                "-fanart.jpeg",
                "-backdrop.jpg",
                "-backdrop.jpeg",
                "-fanart.png",
                "-backdrop.png",
            ]
            .iter()
            .find_map(|suffix| by_name.get(&format!("{name}{suffix}")))
            .or_else(|| {
                [
                    "fanart.jpg",
                    "fanart.jpeg",
                    "backdrop.jpg",
                    "backdrop.jpeg",
                    "background.jpg",
                    "fanart.png",
                    "backdrop.png",
                    "background.png",
                ]
                .iter()
                .find_map(|name| by_name.get(*name))
            });
            let relative = video.strip_prefix(self.root)?;
            let path = relative.to_str().context("Non-UTF-8 media path")?;
            let external = subtitles::sidecars(video, &subs, single, self.series);
            let stamp = signature(self.root, video, &external)?;
            let show_dir = if self.series {
                relative.iter().next().map(|part| self.root.join(part))
            } else {
                None
            };
            let show_nfo = show_dir.as_ref().map(|d| d.join("tvshow.nfo"));
            let show_poster_candidates = show_dir.as_ref().map(|d| {
                [
                    "poster.jpg",
                    "poster.jpeg",
                    "poster.png",
                    "folder.jpg",
                    "folder.png",
                ]
                .into_iter()
                .map(|f| d.join(f))
                .collect::<Vec<_>>()
            });
            let mut hasher = Sha256::new();
            hasher.update(stamp.as_bytes());
            feed_stat(&mut hasher, nfo_path);
            feed_stat(&mut hasher, poster.map(|p| p.as_path()));
            feed_stat(&mut hasher, backdrop.map(|p| p.as_path()));
            feed_stat(&mut hasher, show_nfo.as_deref());
            if let Some(candidates) = &show_poster_candidates {
                for p in candidates {
                    feed_stat(&mut hasher, Some(p.as_path()));
                }
            }
            let fingerprint: [u8; 16] = hasher.finalize()[..16].try_into().unwrap();
            let prior = self.prior.get(path);
            let mut tracks = None;
            let added_at = if prior.is_some() {
                m.mtime()
            } else {
                now() as i64
            };
            let id = if let Some((id, old, data)) = prior {
                if *old == stamp {
                    tracks = data
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .filter(|v| {
                            v.as_object().is_some_and(|map| {
                                map.values().all(|t| {
                                    t["file"]
                                        .as_str()
                                        .is_some_and(|p| self.cache.join(p).is_file())
                                })
                            })
                        });
                    if tracks.is_some() && self.clean.get(path) == Some(&fingerprint) {
                        self.unchanged_visible.push(id.clone());
                        if self.unchanged_visible.len() >= 128 {
                            self.flush()?;
                        }
                        continue;
                    }
                }
                id.clone()
            } else {
                format!(
                    "{}-{}",
                    if self.series { "episode" } else { "film" },
                    Uuid::new_v4().simple()
                )
            };
            let nfo = nfo_path.and_then(metadata::nfo);
            let doc = nfo
                .as_deref()
                .and_then(|n| roxmltree::Document::parse(n).ok());
            let mut episode = None;
            if self.series {
                let Some(mut e) = metadata::episode(relative, doc.as_ref()) else {
                    continue;
                };
                self.show(relative, &mut e)?;
                episode = Some(e);
            }
            let local_meta = metadata::metadata(video, doc.as_ref(), &id, None);
            let tmdb_override = if !self.series {
                tmdb::override_for(self.db, &id, "movie")
            } else {
                None
            };
            let tmdb_hit = if let Some(tid) = tmdb_override {
                tmdb::lookup_movie_by_id(self.db, &self.tmdb_key, tid)
            } else if !self.series && !self.tmdb_key.is_empty() {
                let fallback_dir = dir
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty());
                tmdb::lookup_movie(
                    self.db,
                    &self.tmdb_key,
                    local_meta["title"].as_str().unwrap_or_default(),
                    local_meta["year"].as_u64().map(|y| y as u16),
                    fallback_dir,
                )
            } else {
                None
            };
            let meta_doc = if tmdb_override.is_some() {
                None
            } else {
                doc.as_ref()
            };
            let mut details =
                metadata::metadata(video, meta_doc, &id, tmdb_hit.as_ref().map(|m| &m.info));
            let published_subs = if let Some(existing) = tracks.clone() {
                existing
            } else if !external.is_empty() {
                let cached = self
                    .sidecars_done
                    .get(path)
                    .filter(|(old_stamp, subs)| {
                        old_stamp == &stamp
                            && subs.as_object().is_some_and(|map| {
                                map.values().all(|t| {
                                    t["file"]
                                        .as_str()
                                        .is_some_and(|p| self.cache.join(p).is_file())
                                })
                            })
                    })
                    .map(|(_, subs)| subs.clone());
                if let Some(subs) = cached {
                    subs
                } else {
                    let prepared = subtitles::prepare_sidecars(&external, self.cache, &id)?;
                    self.sidecars_done
                        .insert(path.into(), (stamp.clone(), prepared.clone()));
                    prepared
                }
            } else {
                json!({})
            };
            let mut assets = json!({"video":path,"poster":poster.and_then(|p|p.strip_prefix(self.root).ok()),"subtitles":published_subs});
            if let Some(backdrop) = backdrop {
                assets["backdrop"] = json!(backdrop.strip_prefix(self.root)?);
            }
            if let Some(m) = tmdb_hit {
                assets["tmdb_id"] = json!(m.tmdb_id);
                if let Some(imdb) = m.imdb_id {
                    assets["imdb_id"] = json!(imdb);
                }
                if tmdb_override.is_some() {
                    tmdb::prefer_tmdb_art(
                        &mut assets,
                        m.poster_path.as_deref(),
                        m.backdrop_path.as_deref(),
                    );
                } else {
                    if poster.is_none()
                        && let Some(p) = m.poster_path
                    {
                        assets["tmdb_poster"] = json!(p);
                    }
                    if backdrop.is_none()
                        && let Some(b) = m.backdrop_path
                    {
                        assets["tmdb_backdrop"] = json!(b);
                    }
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
                id,
                stamp,
                tracks: published_subs.to_string(),
                metadata: details.to_string(),
                assets: assets.to_string(),
                added_at,
            });
            self.pending_clean.push((path.into(), fingerprint));
            if self.batch.len() >= 64 {
                self.flush()?;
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
            let show_name = episode["show"].as_str().unwrap_or_default();
            let poster_local = [
                "poster.jpg",
                "poster.jpeg",
                "poster.png",
                "folder.jpg",
                "folder.png",
            ]
            .iter()
            .map(|f| dir.join(f))
            .find(|p| p.symlink_metadata().is_ok_and(|m| m.is_file()));
            let tmdb_override = tmdb::override_for(self.db, id, "tv");
            let tmdb_show = if let Some(tid) = tmdb_override {
                tmdb::lookup_show_by_id(self.db, &self.tmdb_key, tid)
            } else if !self.tmdb_key.is_empty() && (nfo.is_none() || poster_local.is_none()) {
                tmdb::lookup_show(self.db, &self.tmdb_key, show_name)
            } else {
                None
            };
            let show_doc = if tmdb_override.is_some() {
                None
            } else {
                doc.as_ref()
            };
            let mut info =
                metadata::metadata(&dir, show_doc, id, tmdb_show.as_ref().map(|s| &s.info));
            if nfo.is_none() && tmdb_show.is_none() {
                info["title"] = episode["show"].clone();
            }
            let tmdb_poster = tmdb_show
                .as_ref()
                .and_then(|s| s.poster_path.as_deref())
                .filter(|p| tmdb::valid_image_path(p))
                .map(|p| format!("tmdb:{p}"));
            let local_poster = poster_local
                .as_ref()
                .and_then(|p| p.strip_prefix(self.root).ok()?.to_str().map(str::to_owned));
            // A pinned TMDB match keeps its TMDB poster over a local file.
            let poster_value = if tmdb_override.is_some() {
                tmdb_poster.or(local_poster)
            } else {
                local_poster.or(tmdb_poster)
            };
            self.db.execute("INSERT INTO shows(id,metadata,poster) VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET metadata=excluded.metadata,poster=excluded.poster WHERE metadata!=excluded.metadata OR poster IS NOT excluded.poster",params![id,info.to_string(),poster_value])?;
            self.shows.insert(
                id.to_owned(),
                info["title"].as_str().unwrap_or_default().to_owned(),
            );
        }
        episode["show"] = json!(self.shows[id]);
        Ok(())
    }
}
