use std::{
    net::SocketAddr,
    path::{Path as FsPath, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Request, State},
    http::{HeaderValue, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tower_http::{
    cors::{AllowOrigin, CorsLayer},
    services::ServeFile,
};
use uuid::Uuid;

use crate::catalog::{self, Library};

struct Pilot {
    base: String,
    authority: String,
    profile: String,
    library: Library,
    db: Mutex<Connection>,
}

type App = State<Arc<Pilot>>;
type ApiResult<T> = std::result::Result<T, StatusCode>;

pub async fn serve(
    listen: SocketAddr,
    base_url: &str,
    media_dir: &FsPath,
    manifest: &FsPath,
    db_path: &FsPath,
    profile: String,
) -> Result<()> {
    let base = base_url.trim_end_matches('/');
    let uri: Uri = base.parse().context("Read the public base URL")?;
    ensure!(
        matches!(uri.scheme_str(), Some("http" | "https"))
            && uri.path() == "/"
            && uri.query().is_none(),
        "Use an HTTP or HTTPS origin as --base-url, without a path or query"
    );
    let authority = uri
        .authority()
        .context("The base URL needs a host")?
        .to_string();
    ensure!(
        !authority.contains('@'),
        "The base URL cannot include credentials"
    );

    let (library, movies) = Library::load(media_dir, manifest, db_path)?;
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .context("Bind TV listener")?;
    let db = catalog::open_pilot(db_path, &profile, &movies)?;
    let app = Arc::new(Pilot {
        base: base.to_owned(),
        authority,
        profile,
        library,
        db: Mutex::new(db),
    });
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list([
            base.parse::<HeaderValue>()?,
            HeaderValue::from_static("null"),
            HeaderValue::from_static("http://localhost"),
            HeaderValue::from_static("https://localhost"),
            HeaderValue::from_static("http://msx.benzac.de"),
            HeaderValue::from_static("https://msx.benzac.de"),
        ]))
        .allow_methods([Method::GET, Method::HEAD, Method::POST])
        .allow_headers([header::ACCEPT, header::CONTENT_TYPE, header::RANGE])
        .expose_headers([header::ACCEPT_RANGES, header::CONTENT_RANGE]);

    let routes = Router::new()
        .route("/msx/start.json", get(start))
        .route("/msx/menu.json", get(menu))
        .route("/msx/movies.json", get(movies_page))
        .route("/msx/albums.json", get(albums_page))
        .route("/msx/album/{id}", get(album_page))
        .route("/msx/slideshow/{id}", get(slideshow))
        .route("/msx/play/{id}", post(play))
        .route("/msx/progress/{id}/{session}", post(progress))
        .route("/media/movie/{file}", get(movie_file))
        .route("/media/poster/{file}", get(poster_file))
        .route("/media/photo/{album}/{file}", get(photo_file))
        .route("/media/thumbnail/{album}/{file}", get(thumbnail_file))
        .layer(cors)
        .layer(middleware::from_fn_with_state(app.clone(), guard_host))
        .with_state(app);

    eprintln!(
        "Pilot listening on {}. MSX Start Parameter: {base}/msx/start.json",
        listener.local_addr()?
    );
    axum::serve(listener, routes).await?;
    Ok(())
}

async fn guard_host(State(app): App, request: Request, next: Next) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    if !host.is_some_and(|host| host.eq_ignore_ascii_case(&app.authority)) {
        return StatusCode::MISDIRECTED_REQUEST.into_response();
    }
    let is_msx = request.uri().path().starts_with("/msx/");
    let mut response = next.run(request).await;
    if is_msx {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

async fn start(State(app): App) -> Json<Value> {
    Json(json!({
        "name": "BuiMediaCave",
        "version": env!("CARGO_PKG_VERSION"),
        "parameter": format!("menu:{}/msx/menu.json", app.base),
    }))
}

async fn menu(State(app): App) -> Json<Value> {
    let mut menu = vec![json!({
        "label": "Movies",
        "icon": "movie",
        "data": format!("{}/msx/movies.json", app.base)
    })];
    if !app.library.albums.is_empty() {
        menu.push(json!({
            "label": "Photos",
            "icon": "photo",
            "data": format!("{}/msx/albums.json", app.base)
        }));
    }
    Json(json!({"headline": "BuiMediaCave", "menu": menu}))
}

async fn movies_page(State(app): App) -> ApiResult<Json<Value>> {
    let db = app.db.lock().expect("pilot database lock");
    let entries = catalog::entries(&db, &app.profile, None).map_err(internal)?;
    let items: Vec<_> = entries
        .into_iter()
        .map(|entry| {
            let movie = entry.movie;
            let position = entry.playback.position_seconds.floor() as u64;
            let footer = if position > 0 {
                format!("Resume at {}:{:02}", position / 60, position % 60)
            } else if entry.playback.watched {
                "Watched".to_owned()
            } else {
                movie.year.map_or_else(String::new, |year| year.to_string())
            };
            let mut item = json!({
                "title": movie.title,
                "titleFooter": footer,
                "action": format!("execute:{}/msx/play/{}", app.base, movie.id),
            });
            if let Some(poster) = &app.library.movies[&movie.id].poster {
                item["image"] = json!(asset_url(&app, "poster", &movie.id, poster));
            }
            item
        })
        .collect();
    Ok(Json(page("Movies", items)))
}

async fn albums_page(State(app): App) -> Json<Value> {
    let items = app
        .library
        .albums
        .iter()
        .map(|(id, album)| {
            json!({
                "title": album.title,
                "titleFooter": format!("{} photos", album.photos.len()),
                "image": format!("{}/media/thumbnail/{id}/0.jpg", app.base),
                "action": format!("content:{}/msx/album/{id}", app.base)
            })
        })
        .collect::<Vec<_>>();
    Json(page("Photo albums", items))
}

async fn album_page(State(app): App, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let album = app.library.albums.get(&id).ok_or(StatusCode::NOT_FOUND)?;
    let mut items = vec![json!({
        "title": "Play slideshow",
        "icon": "play-arrow",
        "action": format!("slideshow:{}/msx/slideshow/{id}", app.base)
    })];
    items.extend(album.photos.iter().enumerate().map(|(index, photo)| {
        let url = asset_url(&app, "photo", &format!("{id}/{index}"), &photo.image);
        json!({
            "titleFooter": photo.title,
            "image": format!("{}/media/thumbnail/{id}/{index}.jpg", app.base),
            "action": format!("image:{url}")
        })
    }));
    Ok(Json(page(&album.title, items)))
}

async fn slideshow(State(app): App, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let album = app.library.albums.get(&id).ok_or(StatusCode::NOT_FOUND)?;
    let items = album
        .photos
        .iter()
        .enumerate()
        .map(|(index, photo)| {
            json!({
                "imageLabel": photo.title,
                "image": asset_url(&app, "photo", &format!("{id}/{index}"), &photo.image),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "type": "pages",
        "headline": album.title,
        "template": { "type": "default", "layout": "0,0,3,2", "action": "image:context" },
        "items": items
    })))
}

fn page(title: &str, items: Vec<Value>) -> Value {
    json!({
        "type": "pages",
        "headline": title,
        "template": { "type": "separate", "layout": "0,0,3,2", "imageFiller": "cover" },
        "items": items
    })
}

async fn play(State(app): App, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let movie_file = app.library.movies.get(&id).ok_or(StatusCode::NOT_FOUND)?;
    let session = Uuid::new_v4().simple().to_string();
    let mut db = app.db.lock().expect("pilot database lock");
    let entry = catalog::entries(&db, &app.profile, Some(&id))
        .map_err(internal)?
        .pop()
        .ok_or(StatusCode::NOT_FOUND)?;
    let position =
        catalog::begin_playback(&mut db, &app.profile, &id, &session).map_err(internal)?;
    let progress_url = format!("{}/msx/progress/{id}/{session}", app.base);

    let mut properties = Map::new();
    properties.insert(
        "resume:position".to_owned(),
        json!(if position > 0.0 {
            position.floor().to_string()
        } else {
            "none".to_owned()
        }),
    );
    for key in [
        "pause",
        "stop",
        "background",
        "back",
        "end",
        "15t",
        "10%",
        "25%",
        "50%",
        "75%",
        "90%",
    ] {
        properties.insert(
            format!("trigger:{key}"),
            json!(format!("execute:video:silent:accurate:{progress_url}")),
        );
    }
    Ok(msx_action(json!({
        "action": format!("video:{}", asset_url(&app, "movie", &id, &movie_file.video)),
        "data": { "id": id, "playerLabel": entry.movie.title, "properties": properties }
    })))
}

#[derive(Deserialize)]
struct ProgressReport {
    video: Option<Video>,
}

#[derive(Deserialize)]
struct Video {
    data: Option<VideoData>,
}

#[derive(Deserialize)]
struct VideoData {
    position: Option<f64>,
    duration: Option<f64>,
    #[serde(default)]
    ended: bool,
}

async fn progress(
    State(app): App,
    Path((id, session)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let report: ProgressReport =
        serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    if let Some(data) = report.video.and_then(|video| video.data) {
        let duration = data
            .duration
            .filter(|value| value.is_finite() && *value > 0.0);
        let position = data
            .position
            .filter(|value| value.is_finite() && *value >= 0.0);
        if let (Some(position), Some(duration)) = (position, duration) {
            let ended = data.ended || position >= duration;
            let db = app.db.lock().expect("pilot database lock");
            catalog::save_playback(
                &db,
                &app.profile,
                &id,
                &session,
                position.min(duration),
                Some(duration),
                ended,
            )
            .map_err(internal)?;
        }
    }
    Ok(msx_action(json!({ "action": "[]" })))
}

fn msx_action(data: Value) -> Json<Value> {
    Json(json!({"response": {"status": 200, "text": "OK", "data": data}}))
}

fn asset_url(app: &Pilot, kind: &str, id: &str, path: &FsPath) -> String {
    format!(
        "{}/media/{kind}/{id}.{}",
        app.base,
        catalog::extension(path)
    )
}

async fn movie_file(
    State(app): App,
    Path(file): Path<String>,
    req: Request,
) -> ApiResult<Response> {
    let (id, _) = file.rsplit_once('.').ok_or(StatusCode::NOT_FOUND)?;
    let movie = app.library.movies.get(id).ok_or(StatusCode::NOT_FOUND)?;
    serve_asset(&file, &movie.video, req).await
}

async fn poster_file(
    State(app): App,
    Path(file): Path<String>,
    req: Request,
) -> ApiResult<Response> {
    let (id, _) = file.rsplit_once('.').ok_or(StatusCode::NOT_FOUND)?;
    let poster = app
        .library
        .movies
        .get(id)
        .and_then(|movie| movie.poster.as_ref())
        .ok_or(StatusCode::NOT_FOUND)?;
    serve_asset(&file, poster, req).await
}

async fn photo_file(
    State(app): App,
    Path((album, file)): Path<(String, String)>,
    req: Request,
) -> ApiResult<Response> {
    let photo = find_photo(&app, &album, &file)?;
    serve_asset(&file, &photo.image, req).await
}

async fn thumbnail_file(
    State(app): App,
    Path((album, file)): Path<(String, String)>,
    req: Request,
) -> ApiResult<Response> {
    let photo = find_photo(&app, &album, &file)?;
    serve_asset(&file, &photo.thumbnail, req).await
}

fn find_photo<'a>(app: &'a Pilot, album: &str, file: &str) -> ApiResult<&'a catalog::Photo> {
    let (index, _) = file.rsplit_once('.').ok_or(StatusCode::NOT_FOUND)?;
    let index: usize = index.parse().map_err(|_| StatusCode::NOT_FOUND)?;
    app.library
        .albums
        .get(album)
        .and_then(|album| album.photos.get(index))
        .ok_or(StatusCode::NOT_FOUND)
}

async fn serve_asset(file: &str, path: &PathBuf, req: Request) -> ApiResult<Response> {
    if catalog::extension(FsPath::new(file)) != catalog::extension(path) {
        return Err(StatusCode::NOT_FOUND);
    }
    let response = ServeFile::new(path).try_call(req).await.map_err(internal)?;
    Ok(response.into_response())
}

fn internal(error: impl std::fmt::Display) -> StatusCode {
    eprintln!("Pilot request failed: {error}");
    StatusCode::INTERNAL_SERVER_ERROR
}
