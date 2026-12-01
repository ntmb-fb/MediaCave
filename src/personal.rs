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
        atomic::{AtomicUsize, Ordering},
    },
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

pub(crate) async fn preview(
    State(app): App,
    Path((id, size)): Path<(String, String)>,
    req: Request,
) -> ApiResult<Response> {
    let (path, kind, stamp) = tokio::task::block_in_place(|| original(&app, &id))?;
    let (w, h, is_view) = match size.as_str() {
        "thumb.jpg" => (360, 240, false),
        "view.jpg" if kind == "image" => (3840, 2160, true),
        _ => return Err(StatusCode::NOT_FOUND),
    };
    let cache = app.preview_cache.join(format!("{id}-{stamp}-{w}.jpg"));
    let tmp_dir = app.preview_cache.clone();
    static VIEW_PREVIEW: Semaphore = Semaphore::const_new(1);
    let render = move |temp: &FsPath| -> anyhow::Result<()> {
        if kind == "clip" {
            crate::media_command::run_low_priority(
                Command::new("ffmpeg")
                    .args(["-nostdin", "-v", "error", "-threads", "1", "-i"])
                    .arg(&path)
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
            let ext = catalog::extension(&path);
            let decoder = match ext.as_str() {
                "jpg" | "jpeg" => "jpeg",
                "heic" | "heif" => "heic",
                "png" => "png",
                "tif" | "tiff" => "tiff",
                _ => anyhow::bail!("Unsupported photo format"),
            };
            std::fs::create_dir_all(&tmp_dir)?;
            let link_path = tmp_dir.join(format!("in-{}.{ext}", Uuid::new_v4()));
            std::os::unix::fs::symlink(&path, &link_path)?;
            let _link_guard = TempFileGuard(link_path.clone());
            let mut cmd = Command::new("magick");
            cmd.env("MAGICK_TEMPORARY_PATH", &tmp_dir).args([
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
                let ffmpeg_res = render_image_ffmpeg(&path, w, h, temp);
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
                        std::fs::copy(&path, temp)?;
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
