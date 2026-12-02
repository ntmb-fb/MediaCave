use axum::{
    Json,
    extract::{Path, Query, Request, State},
    http::StatusCode,
    response::Response,
};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    future::Future,
    path::{Path as FsPath, PathBuf},
    process::Command,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Notify, Semaphore};
use uuid::Uuid;

use crate::{
    catalog, importer,
    settings::Grid,
    tv::{self, ApiResult, App, Pilot, grid_page, internal},
};

static PREVIEW_LIMIT: AtomicUsize = AtomicUsize::new(1);
static PREVIEW_ACTIVE: Mutex<usize> = Mutex::new(0);
static PREVIEW_NOTIFY: LazyLock<Notify> = LazyLock::new(Notify::new);

pub(crate) fn set_preview_workers(count: usize) {
    PREVIEW_LIMIT.store(count.clamp(1, 2), Ordering::Release);
    PREVIEW_NOTIFY.notify_waiters();
}

struct PreviewPermit;

impl Drop for PreviewPermit {
    fn drop(&mut self) {
        let mut active = PREVIEW_ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        *active = active.saturating_sub(1);
        PREVIEW_NOTIFY.notify_one();
    }
}

async fn acquire_preview_slot() -> PreviewPermit {
    loop {
        let notified = PREVIEW_NOTIFY.notified();
        tokio::pin!(notified);
        {
            let mut active = PREVIEW_ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
            if *active < PREVIEW_LIMIT.load(Ordering::Acquire) {
                *active += 1;
                return PreviewPermit;
            }
            notified.as_mut().enable();
        }
        notified.await;
    }
}

pub(crate) fn roots() -> BTreeMap<String, PathBuf> {
    [
        ("photo", "MEDIACAVE_PHOTO_DIR", "/photo"),
        ("home", "MEDIACAVE_HOMEVIDEOS_DIR", "/video/HomeVideos"),
        ("misc", "MEDIACAVE_MISC_VIDEO_DIR", "/video/Misc"),
    ]
    .into_iter()
    .filter_map(|(id, key, default)| {
        let path = std::env::var_os(key).map(PathBuf::from).or_else(|| {
            FsPath::new(default)
                .is_dir()
                .then(|| PathBuf::from(default))
        })?;
        Some((id.into(), path))
    })
    .collect()
}

#[derive(Default, Deserialize)]
pub(crate) struct Browse {
    #[serde(default)]
    shield: bool,
    #[serde(default)]
    offset: u32,
}

pub(crate) fn root_title(id: &str) -> &str {
    match id {
        "photo" => "Photo folders",
        "home" => "HomeVideos",
        "misc" => "Misc",
        _ => id,
    }
}

pub(crate) fn folder_tile(app: &Pilot, id: &str, title: &str, shield: bool) -> Value {
    json!({"title":title,"icon":"folder","action":format!("content:{}/msx/folders/{id}?shield={shield}",app.base)})
}

pub(crate) fn folder_preview_urls(
    app: &Pilot,
    db: &rusqlite::Connection,
    folder_id: &str,
    limit: usize,
) -> rusqlite::Result<Vec<String>> {
    let ids = folder_preview_ids(db, folder_id, limit)?;
    Ok(ids
        .into_iter()
        .map(|id| format!("{}/media/album-preview/{id}/thumb.jpg", app.base))
        .collect())
}

fn folder_preview_ids(
    db: &rusqlite::Connection,
    folder_id: &str,
    limit: usize,
) -> rusqlite::Result<Vec<String>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut stmt_media = db.prepare_cached(
        "SELECT id FROM personal WHERE parent=?1 AND kind IN ('image','clip') LIMIT ?2",
    )?;
    let mut stmt_dirs =
        db.prepare_cached("SELECT id FROM personal WHERE parent=?1 AND kind='folder' LIMIT 8")?;

    let mut out = Vec::with_capacity(limit);
    let mut query_media = |dir: &str, max: usize| -> rusqlite::Result<Vec<String>> {
        stmt_media
            .query_map(params![dir, max as i64], |r| r.get::<_, String>(0))?
            .collect()
    };
    let mut query_dirs = |dir: &str| -> rusqlite::Result<Vec<String>> {
        stmt_dirs
            .query_map([dir], |r| r.get::<_, String>(0))?
            .collect()
    };

    for id in query_media(folder_id, limit)? {
        if out.len() == limit {
            return Ok(out);
        }
        out.push(id);
    }
    if out.len() == limit {
        return Ok(out);
    }

    let child_dirs = query_dirs(folder_id)?;
    let mut visits = 0usize;
    let mut stack_queue: Vec<(String, u8)> = Vec::new();

    // First pass: pick one preview from each direct subfolder for variety.
    for sub in &child_dirs {
        if out.len() == limit || visits >= 32 {
            break;
        }
        let mut cursor = vec![(sub.clone(), 0u8)];
        let mut found = None;
        while let Some((dir, depth)) = cursor.pop() {
            if visits >= 32 {
                break;
            }
            visits += 1;
            if let Some(id) = query_media(&dir, 1)?.into_iter().next() {
                found = Some(id);
                break;
            }
            if depth < 4 {
                let mut nested = query_dirs(&dir)?;
                nested.reverse();
                for n in nested {
                    cursor.push((n, depth + 1));
                }
            }
        }
        if let Some(id) = found
            && !out.contains(&id)
        {
            out.push(id);
        }
        stack_queue.push((sub.clone(), 0));
    }

    // Second pass: fill any remaining slots if there were fewer subfolders than `limit`.
    let mut idx = 0usize;
    while out.len() < limit && idx < stack_queue.len() && visits < 48 {
        let (dir, depth) = stack_queue[idx].clone();
        idx += 1;
        visits += 1;
        for id in query_media(&dir, limit)? {
            if !out.contains(&id) {
                out.push(id);
                if out.len() == limit {
                    return Ok(out);
                }
            }
        }
        if depth < 4 {
            for n in query_dirs(&dir)? {
                stack_queue.push((n, depth + 1));
            }
        }
    }

    Ok(out)
}

pub(crate) async fn homes(State(app): App, Query(q): Query<Browse>) -> ApiResult<Json<Value>> {
    let items = ["home", "misc"]
        .iter()
        .filter(|id| app.personal.contains_key(**id))
        .map(|id| folder_tile(&app, id, root_title(id), q.shield))
        .collect();
    tokio::task::block_in_place(|| {
        let count = Grid::Videos.per_page(&app.database()).map_err(internal)?;
        Ok(Json(grid_page("Home videos", items, count)))
    })
}

pub(crate) fn folder_info(app: &Pilot, id: &str) -> ApiResult<(String, String)> {
    if app.personal.contains_key(id) {
        return Ok((id.into(), root_title(id).into()));
    }
    let (source, title): (String, String) = app
        .database()
        .query_row(
            "SELECT source,title FROM personal WHERE id=? AND kind='folder'",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)?
        .ok_or(StatusCode::NOT_FOUND)?;
    app.personal
        .contains_key(&source)
        .then_some((source, title))
        .ok_or(StatusCode::NOT_FOUND)
}

pub(crate) async fn folder(
    State(app): App,
    Path(id): Path<String>,
    Query(q): Query<Browse>,
) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let (source, title) = folder_info(&app, &id)?;
        let db = app.database();
        let mut stmt = db
            .prepare(
                "SELECT i.id,i.title,i.kind,coalesce(p.position,0),coalesce(p.watched,0),p.duration
        FROM personal i LEFT JOIN playback p ON p.movie=i.id AND p.profile=?1 WHERE parent=?2
        ORDER BY i.kind='folder' DESC, i.title COLLATE NOCASE,i.id LIMIT 61 OFFSET ?3",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![app.profile, id, q.offset], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, f64>(3)?,
                    r.get::<_, bool>(4)?,
                    r.get::<_, Option<f64>>(5)?,
                ))
            })
            .map_err(internal)?;
        let mut items = Vec::new();
        if q.offset == 0
            && db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM personal WHERE parent=? AND kind='image')",
                    [&id],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(internal)?
        {
            items.push(json!({"title":"Play slideshow","icon":"play-arrow","action":format!("slideshow:{}/msx/folder-slides/{id}",app.base)}));
        }
        for (n, row) in rows.enumerate() {
            let (key, name, kind, pos, watched, duration) = row.map_err(internal)?;
            if n == 60 {
                items.push(json!({"title":"Next page","icon":"arrow-forward","action":format!("content:{}/msx/folders/{id}?offset={}&shield={}",app.base,u64::from(q.offset)+60,q.shield)}));
                break;
            }
            let thumb = format!("{}/media/album-preview/{key}/thumb.jpg", app.base);
            items.push(match kind.as_str() {
            "folder"=>folder_tile(&app,&key,&name,q.shield),
            "clip"=>{
                let mut tile=json!({"title":name,"image":thumb,"titleFooter":tv::playback_footer(pos,watched,None),
                    "action":format!("execute:{}/msx/play/{key}?player=html5x",app.base)});
                tv::apply_plex_progress(&mut tile, pos, duration, watched);
                if q.shield {tile["options"]=json!({"headline":"Playback","items":[{"title":"Play in VLC","action":format!("execute:{}/msx/play/{key}?player=vlc",app.base)}]});}
                tile
            }
            _=>json!({"title":name,"image":thumb,"action":format!("image:{}/media/album-preview/{key}/view.jpg",app.base)})
        });
        }
        let grid = if source == "photo" {
            Grid::Photos
        } else {
            Grid::Videos
        };
        Ok(Json(grid_page(
            &title,
            items,
            grid.per_page(&db).map_err(internal)?,
        )))
    })
}

pub(crate) async fn slides(State(app): App, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let (_, title) = folder_info(&app, &id)?;
        let db = app.database();
        let mut stmt=db.prepare("SELECT id,title FROM personal WHERE parent=? AND kind='image' ORDER BY title COLLATE NOCASE,id").map_err(internal)?;
        let items=stmt.query_map([id],|r| {
        let key:String=r.get(0)?;
        Ok(json!({"imageLabel":r.get::<_,String>(1)?,"image":format!("{}/media/album-preview/{key}/view.jpg",app.base)}))
    }).map_err(internal)?.collect::<rusqlite::Result<Vec<_>>>().map_err(internal)?;
        Ok(Json(
            json!({"type":"pages","headline":title,"template":{"type":"default","layout":"0,0,3,2","action":"image:context"},"items":items}),
        ))
    })
}

fn original(app: &Pilot, id: &str) -> ApiResult<(PathBuf, String, String)> {
    let (source, relative, kind, stamp): (String, String, String, String) = app
        .database()
        .query_row(
            "SELECT source,path,kind,stamp FROM personal WHERE id=? AND kind!='folder'",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(internal)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let root = app
        .personal
        .get(&source)
        .ok_or(StatusCode::NOT_FOUND)?
        .canonicalize()
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let path = importer::resolve(&root, FsPath::new(&relative))?;
    if path != root.join(relative) {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok((path, kind, stamp))
}

pub(crate) fn clip(app: &Pilot, id: &str) -> ApiResult<catalog::MovieFiles> {
    let (path, kind, _) = original(app, id)?;
    if kind != "clip" {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(catalog::MovieFiles {
        video: path,
        ..Default::default()
    })
}

pub(crate) async fn cached_jpeg(
    cache: PathBuf,
    slots: &'static Semaphore,
    render: impl FnOnce(&FsPath) -> anyhow::Result<()> + Send + 'static,
    req: Request,
) -> ApiResult<Response> {
    cached_jpeg_with(
        cache,
        async { slots.acquire().await.map_err(internal) },
        render,
        req,
    )
    .await
}

async fn cached_jpeg_with<P, F>(
    cache: PathBuf,
    acquire: F,
    render: impl FnOnce(&FsPath) -> anyhow::Result<()> + Send + 'static,
    req: Request,
) -> ApiResult<Response>
where
    P: Send + 'static,
    F: Future<Output = ApiResult<P>>,
{
    if !tokio::fs::try_exists(&cache).await.map_err(internal)? {
        let permit = acquire.await?;
        let target = cache.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            let _permit = permit;
            if target.is_file() {
                return Ok(());
            }
            let dir = target.parent().expect("cache directory");
            std::fs::create_dir_all(dir)?;
            let temp = dir.join(format!("{}.jpg", Uuid::new_v4()));
            let result = render(&temp).and_then(|()| Ok(std::fs::rename(&temp, &target)?));
            if result.is_err() {
                let _ = std::fs::remove_file(&temp);
            }
            result
        })
        .await
        .map_err(internal)?
        .map_err(internal)?;
    }
    tv::serve_asset("image.jpg", &cache, req).await
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn render_image_ffmpeg(path: &FsPath, w: u32, h: u32, temp: &FsPath) -> anyhow::Result<()> {
    crate::media_command::run_low_priority(
        Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-threads", "1", "-i"])
            .arg(path)
            .args([
                "-an",
                "-frames:v",
                "1",
                "-vf",
                &format!("scale={w}:{h}:force_original_aspect_ratio=decrease"),
                "-q:v",
                "3",
                "-threads",
                "1",
            ])
            .arg(temp),
        crate::media_command::PREVIEW,
    )
}

/// Unix time of the last preview request from a viewer. The warmer waits
/// while viewers browse, so their thumbnails come first.
static LAST_REQUEST: AtomicU64 = AtomicU64::new(0);
const THUMB_W: u32 = 360;
const THUMB_H: u32 = 240;
const BROWSE_PAUSE_SECS: u64 = 20;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn thumb_cache(cache_dir: &FsPath, id: &str, stamp: &str) -> PathBuf {
    cache_dir.join(format!("{id}-{stamp}-{THUMB_W}.jpg"))
}

struct WarmItem {
    id: String,
    source: String,
    path: String,
    kind: String,
    stamp: String,
}

/// Starts a background thread that makes missing photo and clip thumbnails
/// ahead of time. It uses the preview worker limit, runs at low priority, and
/// pauses while a viewer requests previews. Folder collage images come first.
pub(crate) fn start_warmer(db: &FsPath, cache_dir: &FsPath, roots: BTreeMap<String, PathBuf>) {
    if roots.is_empty() {
        return;
    }
    let (db, cache_dir) = (db.to_owned(), cache_dir.to_owned());
    let spawned = std::thread::Builder::new()
        .name("thumb-warmer".into())
        .spawn(move || {
            let roots: BTreeMap<String, PathBuf> = roots
                .into_iter()
                .filter_map(|(k, v)| v.canonicalize().ok().map(|v| (k, v)))
                .collect();
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().build() else {
                eprintln!("Thumbnail warmer: no runtime");
                return;
            };
            let mut failed = std::collections::HashSet::new();
            std::thread::sleep(Duration::from_secs(90));
            loop {
                if let Err(err) = warm_pass(&rt, &db, &cache_dir, &roots, &mut failed) {
                    eprintln!("Thumbnail warmer: {err:#}");
                }
                std::thread::sleep(Duration::from_secs(30 * 60));
            }
        });
    if let Err(err) = spawned {
        eprintln!("Thumbnail warmer did not start: {err}");
    }
}

fn warm_batch(db: &FsPath, sql: &str, after: &str) -> anyhow::Result<Vec<WarmItem>> {
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([after], |r| {
        Ok(WarmItem {
            id: r.get(0)?,
            source: r.get(1)?,
            path: r.get(2)?,
            kind: r.get(3)?,
            stamp: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

// First the images that folder collages show, then everything else.
// Each batch opens a short read so the database can checkpoint between batches.
const COLLAGE: &str = "SELECT id,source,path,kind,stamp FROM (
        SELECT id,source,path,kind,stamp,
           row_number() OVER (PARTITION BY parent ORDER BY title COLLATE NOCASE, id) AS n
        FROM personal WHERE kind IN ('image','clip'))
     WHERE n <= 4 AND id > ?1 ORDER BY id LIMIT 200";
const ALL: &str = "SELECT id,source,path,kind,stamp FROM personal
     WHERE kind IN ('image','clip') AND id > ?1 ORDER BY id LIMIT 200";

fn warm_pass(
    rt: &tokio::runtime::Runtime,
    db: &FsPath,
    cache_dir: &FsPath,
    roots: &BTreeMap<String, PathBuf>,
    failed: &mut std::collections::HashSet<String>,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(cache_dir)?;
    for sql in [COLLAGE, ALL] {
        let mut after = String::new();
        loop {
            let batch = warm_batch(db, sql, &after)?;
            let Some(last) = batch.last() else { break };
            after = last.id.clone();
            for item in batch {
                warm_one(rt, &item, cache_dir, roots, failed);
            }
        }
    }
    Ok(())
}

fn warm_one(
    rt: &tokio::runtime::Runtime,
    item: &WarmItem,
    cache_dir: &FsPath,
    roots: &BTreeMap<String, PathBuf>,
    failed: &mut std::collections::HashSet<String>,
) {
    let target = thumb_cache(cache_dir, &item.id, &item.stamp);
    let key = format!("{}-{}", item.id, item.stamp);
    if target.is_file() || failed.contains(&key) {
        return;
    }
    let Some(root) = roots.get(&item.source) else {
        return;
    };
    let path = root.join(&item.path);
    // Skip paths that leave the media root, the same rule as `original`.
    if !path.canonicalize().is_ok_and(|p| p == path) {
        return;
    }
    // Wait until viewers have not asked for a preview for a short time.
    while now_secs().saturating_sub(LAST_REQUEST.load(Ordering::Relaxed)) < BROWSE_PAUSE_SECS {
        std::thread::sleep(Duration::from_secs(2));
    }
    let _slot = rt.block_on(acquire_preview_slot());
    if target.is_file() {
        return;
    }
    let temp = cache_dir.join(format!("{}.jpg", Uuid::new_v4()));
    let result = render_preview(&path, &item.kind, THUMB_W, THUMB_H, false, cache_dir, &temp)
        .and_then(|()| Ok(std::fs::rename(&temp, &target)?));
    if let Err(err) = result {
        let _ = std::fs::remove_file(&temp);
        eprintln!("Thumbnail warmer skipped {}: {err:#}", item.path);
        failed.insert(key);
    }
}

/// Renders a JPEG preview of a photo or clip at most `w` x `h` pixels into `temp`.
fn render_preview(
    path: &FsPath,
    kind: &str,
    w: u32,
    h: u32,
    is_view: bool,
    tmp_dir: &FsPath,
    temp: &FsPath,
) -> anyhow::Result<()> {
    if kind == "clip" {
        crate::media_command::run_low_priority(
            Command::new("ffmpeg")
                .args(["-nostdin", "-v", "error", "-threads", "1", "-i"])
                .arg(path)
                .args([
                    "-an",
                    "-frames:v",
                    "1",
                    "-vf",
                    &format!("scale={w}:{h}:force_original_aspect_ratio=decrease"),
                    "-threads",
                    "1",
                ])
                .arg(temp),
            crate::media_command::PREVIEW,
        )?;
    } else {
        let ext = catalog::extension(path);
        let decoder = match ext.as_str() {
            "jpg" | "jpeg" => "jpeg",
            "heic" | "heif" => "heic",
            "png" => "png",
            "tif" | "tiff" => "tiff",
            _ => anyhow::bail!("Unsupported photo format"),
        };
        std::fs::create_dir_all(tmp_dir)?;
        let link_path = tmp_dir.join(format!("in-{}.{ext}", Uuid::new_v4()));
        std::os::unix::fs::symlink(path, &link_path)?;
        let _link_guard = TempFileGuard(link_path.clone());
        let mut cmd = Command::new("magick");
        cmd.env("MAGICK_TEMPORARY_PATH", tmp_dir).args([
            "-limit", "thread", "1", "-limit", "memory", "256MiB", "-limit", "map", "512MiB",
            "-limit", "disk", "1GiB", "-limit", "time", "55",
        ]);
        if decoder == "jpeg" {
            cmd.args(["-define", &format!("jpeg:size={w}x{h}")]);
        }
        let magick_res = crate::media_command::run_low_priority(
            cmd.args([
                &format!("{decoder}:{}[0]", link_path.display()),
                "-auto-orient",
                "-thumbnail",
                &format!("{w}x{h}>"),
                "-background",
                "black",
                "-alpha",
                "remove",
                "-colorspace",
                "sRGB",
                "-strip",
                "-quality",
                "86",
            ])
            .arg(temp),
            crate::media_command::PREVIEW,
        );
        let magick_ok = magick_res.is_ok() && temp.metadata().is_ok_and(|m| m.len() > 0);
        if !magick_ok {
            if let Err(err) = &magick_res {
                eprintln!("magick preview fallback for {}: {err}", path.display());
            }
            let _ = std::fs::remove_file(temp);
            let ffmpeg_res = render_image_ffmpeg(path, w, h, temp);
            let ffmpeg_ok = ffmpeg_res.is_ok() && temp.metadata().is_ok_and(|m| m.len() > 0);
            if !ffmpeg_ok {
                if let Err(err) = &ffmpeg_res {
                    eprintln!("ffmpeg preview fallback for {}: {err}", path.display());
                }
                let _ = std::fs::remove_file(temp);
                if is_view
                    && matches!(ext.as_str(), "jpg" | "jpeg")
                    && path
                        .metadata()
                        .is_ok_and(|m| m.len() > 0 && m.len() <= 25 * 1024 * 1024)
                {
                    std::fs::copy(path, temp)?;
                } else {
                    magick_res?;
                }
            }
        }
    }
    anyhow::ensure!(
        temp.metadata()?.len() > 0,
        "Could not render preview for {}",
        path.display()
    );
    Ok(())
}

pub(crate) async fn preview(
    State(app): App,
    Path((id, size)): Path<(String, String)>,
    req: Request,
) -> ApiResult<Response> {
    LAST_REQUEST.store(now_secs(), Ordering::Relaxed);
    let (path, kind, stamp) = tokio::task::block_in_place(|| original(&app, &id))?;
    let (w, h, is_view) = match size.as_str() {
        "thumb.jpg" => (THUMB_W, THUMB_H, false),
        "view.jpg" if kind == "image" => (3840, 2160, true),
        _ => return Err(StatusCode::NOT_FOUND),
    };
    let cache = app.preview_cache.join(format!("{id}-{stamp}-{w}.jpg"));
    let tmp_dir = app.preview_cache.clone();
    static VIEW_PREVIEW: Semaphore = Semaphore::const_new(1);
    let render = move |temp: &FsPath| -> anyhow::Result<()> {
        render_preview(&path, &kind, w, h, is_view, &tmp_dir, temp)
    };
    if is_view {
        cached_jpeg_with(
            cache,
            async { VIEW_PREVIEW.acquire().await.map_err(internal) },
            render,
            req,
        )
        .await
    } else {
        cached_jpeg_with(
            cache,
            async { Ok(acquire_preview_slot().await) },
            render,
            req,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn warmer_lists_collage_images_first_then_all() {
        let dir = tempfile_dir();
        let db = dir.join("w.sqlite");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE personal(id TEXT PRIMARY KEY,source TEXT,parent TEXT,path TEXT,title TEXT,kind TEXT,stamp TEXT);",
        )
        .unwrap();
        for n in 0..6 {
            conn.execute(
                "INSERT INTO personal VALUES(?1,'photo','a',?2,?2,'image','s')",
                params![format!("a{n}"), format!("p{n}.jpg")],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO personal VALUES('b0','photo','b','b.mov','b','clip','s')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO personal VALUES('f','photo','a','sub','sub','folder','s')",
            [],
        )
        .unwrap();
        drop(conn);
        let collage: Vec<_> = warm_batch(&db, COLLAGE, "")
            .unwrap()
            .into_iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(collage, ["a0", "a1", "a2", "a3", "b0"]);
        let all = warm_batch(&db, ALL, "a4").unwrap();
        assert_eq!(
            all.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["a5", "b0"]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn tempfile_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mediacave-warm-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn folder_previews_spread_across_subfolders_and_fill_nested() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE personal (id TEXT PRIMARY KEY,source TEXT NOT NULL,parent TEXT NOT NULL,path TEXT NOT NULL,title TEXT NOT NULL,kind TEXT NOT NULL,stamp TEXT NOT NULL);
             CREATE INDEX personal_parent_kind ON personal(parent, kind);
             INSERT INTO personal VALUES
               ('f-a','photo','photo','A','A','folder',''),
               ('f-b','photo','photo','B','B','folder',''),
               ('f-c','photo','photo','C','C','folder',''),
               ('f-c1','photo','f-c','C/1','1','folder',''),
               ('img-a1','photo','f-a','A/1.jpg','1.jpg','image','1-1'),
               ('img-a2','photo','f-a','A/2.jpg','2.jpg','image','1-1'),
               ('img-b1','photo','f-b','B/1.jpg','1.jpg','image','1-1'),
               ('img-c1','photo','f-c1','C/1/1.jpg','1.jpg','image','1-1'),
               ('img-c2','photo','f-c1','C/1/2.jpg','2.jpg','image','1-1'),
               ('clip-1','home','home','v1.mp4','v1.mp4','clip','1-1');",
        )
        .unwrap();

        // Root photo folder picks one from each subfolder (A, B, C/1) then fills to 4.
        let root = folder_preview_ids(&db, "photo", 4).unwrap();
        assert_eq!(root.len(), 4);
        assert!(root.contains(&"img-a1".to_string()));
        assert!(root.contains(&"img-b1".to_string()));
        assert!(root.contains(&"img-c1".to_string()));

        // Nested folder with a single subfolder still gathers multiple images from inside it.
        let nested = folder_preview_ids(&db, "f-c", 4).unwrap();
        assert_eq!(nested, vec!["img-c1", "img-c2"]);

        // Video root folder returns its clip.
        let videos = folder_preview_ids(&db, "home", 4).unwrap();
        assert_eq!(videos, vec!["clip-1"]);

        // Empty folder returns no previews.
        let empty = folder_preview_ids(&db, "missing", 4).unwrap();
        assert!(empty.is_empty());
    }
}
