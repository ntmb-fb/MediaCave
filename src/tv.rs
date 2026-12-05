use std::{
    net::SocketAddr,
    path::{Path as FsPath, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, Request, State},
    http::{HeaderValue, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use tower_http::{
    cors::{AllowOrigin, CorsLayer},
    services::ServeFile,
};
use uuid::Uuid;

use crate::{
    catalog::{self, Library},
    importer::tmdb::{self, ImageKind},
    settings::Grid,
};

pub(crate) struct Pilot {
    pub(crate) base: String,
    authority: String,
    default_port: u16,
    pub(crate) profile: String,
    pub(crate) library: Library,
    pub(crate) film: Option<PathBuf>,
    pub(crate) db_path: PathBuf,
    pub(crate) series: Option<PathBuf>,
    pub(crate) shield_series: Option<PathBuf>,
    pub(crate) captions: PathBuf,
    pub(crate) personal: BTreeMap<String, PathBuf>,
    pub(crate) preview_cache: PathBuf,
    pub(crate) artwork: PathBuf,
    pub(crate) db: Mutex<Connection>,
    pub(crate) ask: crate::ask::Sessions,
}

pub(crate) type App = State<Arc<Pilot>>;
pub(crate) type ApiResult<T> = std::result::Result<T, StatusCode>;

pub(crate) const PLEX_GOLD: &str = "#e5a00d";
pub(crate) const PLEX_CTA: &str = "#b87600";
pub(crate) const PLEX_SURFACE: &str = "#151921";
pub(crate) const PLEX_PANEL: &str = "msx-black-soft";
pub(crate) const PLEX_MUTED: &str = "#a8b2c1";

pub(crate) fn apply_plex_progress(
    item: &mut Value,
    position: f64,
    duration: Option<f64>,
    watched: bool,
) {
    if watched {
        item["badge"] = json!(format!("{{ico:{PLEX_SURFACE}:check}}"));
        item["badgeColor"] = json!(PLEX_GOLD);
    } else if position >= 1.0
        && let Some(duration) = duration.filter(|d| d.is_finite() && *d > 0.0)
    {
        item["progress"] = json!((position / duration).clamp(0.0, 1.0));
        item["progressColor"] = json!(PLEX_GOLD);
    }
}

#[derive(Default, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Player {
    #[default]
    Standard,
    Html5x,
    Vlc,
}

impl Pilot {
    pub(crate) fn database(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }
}
impl Player {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Html5x => "html5x",
            Self::Vlc => "vlc",
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum MovieSort {
    #[default]
    Title,
    Reverse,
    Newest,
    Oldest,
    Recent,
    First,
}

impl MovieSort {
    fn option(self) -> (&'static str, &'static str) {
        match self {
            Self::Title => ("title", "Title A–Z"),
            Self::Reverse => ("reverse", "Title Z–A"),
            Self::Newest => ("newest", "Newest first"),
            Self::Oldest => ("oldest", "Oldest first"),
            Self::Recent => ("recent", "Recently added"),
            Self::First => ("first", "First added"),
        }
    }

    fn range_label(self, movie: &catalog::MovieSummary, added: Option<&(i64, String)>) -> String {
        match self {
            Self::Newest | Self::Oldest => movie.year.map_or_else(
                || format!("Year unknown · {}", movie.title),
                |year| format!("{year} · {}", movie.title),
            ),
            Self::Recent | Self::First => format!(
                "{} · {}",
                added.map_or("Date unknown", |a| a.1.as_str()),
                movie.title
            ),
            _ => movie.title.clone(),
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct PlayerQuery {
    #[serde(default)]
    pub(crate) player: Player,
    pub(crate) subtitle: Option<String>,
    #[serde(default)]
    pub(crate) shield: bool,
    #[serde(default)]
    all: bool,
    range: Option<usize>,
    #[serde(default)]
    sort: MovieSort,
}

impl PlayerQuery {
    fn movie_list_url(&self, base: &str, sort: MovieSort) -> String {
        format!(
            "{base}/msx/movies.json?player={}&all={}&sort={}",
            self.navigation(),
            self.all,
            sort.option().0
        )
    }

    pub(crate) fn navigation(&self) -> String {
        if self.shield {
            format!("{}&shield=true", self.player.name())
        } else {
            self.player.name().into()
        }
    }
}

#[derive(Deserialize)]
struct MenuQuery {
    platform: Option<String>,
}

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

    let default_port = if uri.scheme_str() == Some("https") {
        443
    } else {
        80
    };
    let authority =
        normalize_authority(&authority, default_port).context("Invalid base URL authority")?;
    let base = format!("{}://{authority}", uri.scheme_str().unwrap());
    let (library, movies) = Library::load(media_dir, manifest, db_path)?;
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .context("Bind TV listener")?;
    let film = std::env::var_os("MEDIACAVE_FILM_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            FsPath::new("/film")
                .is_dir()
                .then(|| PathBuf::from("/film"))
        });
    let shield_series = std::env::var_os("MEDIACAVE_SHIELD_SERIES_DIR").map(PathBuf::from);
    if let Some(path) = &shield_series {
        ensure!(
            path.is_absolute(),
            "Use the absolute series path on the Shield"
        );
    }
    let captions = db_path.with_extension("subtitles");
    let series = std::env::var_os("MEDIACAVE_SERIES_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            FsPath::new("/serie")
                .is_dir()
                .then(|| PathBuf::from("/serie"))
        });
    let db = catalog::open_pilot(
        db_path,
        &profile,
        &movies,
        &library,
        film.is_some(),
        series.is_some(),
    )?;
    crate::connections::init(&db)?;
    crate::settings::init(&db)?;
    crate::assistant::init(&db)?;
    crate::lg_devmode::init(&db)?;
    crate::mediainfo::init(&db)?;
    for (root, kind) in [(film.as_ref(), "film"), (series.as_ref(), "series")] {
        let Some(root) = root else { continue };
        let ignore = library
            .movies
            .values()
            .map(|m| &m.video)
            .collect::<Vec<_>>();
        crate::importer::start(root, db_path, &captions, &ignore, kind)?;
    }
    let personal = crate::personal::roots();
    crate::importer::start_personal(&personal, db_path)?;
    crate::personal::start_warmer(
        db_path,
        &db_path.with_extension("previews"),
        personal.clone(),
    );
    crate::cache::start(db_path, &library)?;
    crate::lg_devmode::start(db_path)?;
    let app = Arc::new(Pilot {
        personal,
        db_path: db_path.to_owned(),
        preview_cache: db_path.with_extension("previews"),
        artwork: db_path.with_extension("artwork"),
        base: base.to_owned(),
        authority,
        default_port,
        profile,
        library,
        film,
        series,
        shield_series,
        captions,
        db: Mutex::new(db),
        ask: crate::ask::Sessions::default(),
    });
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list([
            base.parse::<HeaderValue>()?,
            HeaderValue::from_static("http://localhost"),
            HeaderValue::from_static("https://localhost"),
            HeaderValue::from_static("http://msx.benzac.de"),
            HeaderValue::from_static("https://msx.benzac.de"),
        ]))
        .allow_methods([Method::GET, Method::HEAD, Method::POST])
        .allow_headers([header::ACCEPT, header::CONTENT_TYPE, header::RANGE])
        .expose_headers([header::ACCEPT_RANGES, header::CONTENT_RANGE]);

    let routes = Router::new()
        .route(
            "/msx/vendor/tvx-plugin.min.js",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "application/javascript")],
                    include_str!("msx/vendor/tvx-plugin.min.js"),
                )
            }),
        )
        .route(
            "/msx/vendor/html5x.js",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "application/javascript")],
                    include_str!("msx/vendor/html5x.js"),
                )
            }),
        )
        .route("/msx/start.json", get(start))
        .route("/msx/menu.json", get(menu))
        .route("/msx/home.json", get(crate::home::page))
        .route("/msx/ask-plugin.html", get(crate::ask::plugin))
        .route("/msx/ask.html", get(crate::ask::keyboard))
        .route("/msx/ask-qr/{id}", get(crate::ask::phone_qr))
        .route("/msx/ask-session", post(crate::ask::begin))
        .route(
            "/msx/ask-session/{id}/follow-up",
            post(crate::ask::follow_up),
        )
        .route(
            "/msx/ask-session/{id}",
            get(crate::ask::results).post(crate::ask::submit),
        )
        .route("/msx/movies.json", get(movies_page))
        .route("/msx/movie-sort.json", get(movie_sort_page))
        .route(
            "/msx/watched/{kind}/{id}/{value}",
            post(crate::details::set_watched),
        )
        .route(
            "/msx/fetch-subtitles/{id}",
            post(crate::subtitles_fetch::fetch_for_movie),
        )
        .route(
            "/msx/fetch-tmdb/{id}",
            post(crate::details::fetch_tmdb_movie),
        )
        .route(
            "/msx/show/{id}/fetch-tmdb",
            post(crate::details::fetch_tmdb_show),
        )
        .route("/msx/details/{id}", get(crate::details::video))
        .route("/msx/media-info/{id}", get(crate::details::media_info))
        .route("/msx/show/{show}/details", get(crate::details::show))
        .route(
            "/media/show-poster/{show}",
            get(crate::details::show_poster),
        )
        .route("/msx/shows.json", get(crate::series::shows))
        .route("/msx/show/{show}", get(crate::series::seasons))
        .route("/msx/show/{show}/{season}", get(crate::series::season))
        .route("/msx/complete/{id}/{session}", post(complete))
        .route("/msx/folders/{id}", get(crate::personal::folder))
        .route("/msx/home-videos.json", get(crate::personal::homes))
        .route("/msx/folder-slides/{id}", get(crate::personal::slides))
        .route(
            "/media/album-preview/{id}/{size}",
            get(crate::personal::preview),
        )
        .route("/msx/albums.json", get(albums_page))
        .route("/msx/album/{id}", get(album_page))
        .route("/msx/slideshow/{id}", get(slideshow))
        .route("/msx/play/{id}", post(play))
        .route("/msx/progress/{id}/{session}", post(progress))
        .route("/msx/vlc-result/{id}/{session}", post(vlc_result))
        .route("/msx/vlc.html", get(vlc_plugin))
        .route("/msx/html5x.html", get(html5x_plugin))
        .route("/media/movie/{file}", get(movie_file))
        .route("/media/subtitle/{id}/{file}", get(subtitle_file))
        .route("/media/poster/{file}", get(poster_file))
        .route("/media/backdrop/{file}", get(backdrop_file))
        .route("/media/cast/{file}", get(cast_file))
        .route("/media/photo/{album}/{file}", get(photo_file))
        .route("/media/thumbnail/{album}/{file}", get(thumbnail_file))
        .merge(crate::webui::routes())
        .layer(cors)
        .merge(crate::settings::routes());
    let shutdown_app = app.clone();
    let routes = routes
        .layer(middleware::from_fn_with_state(app.clone(), guard_host))
        .with_state(app);

    eprintln!(
        "Pilot listening on {}. MSX Start Parameter: {base}/msx/start.json",
        listener.local_addr()?
    );
    axum::serve(listener, routes)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    let _ = shutdown_app
        .database()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    Ok(())
}

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_shutdown_signal(_: libc::c_int) {
    SHUTDOWN.store(true, Ordering::SeqCst);
}

async fn shutdown_signal() {
    unsafe {
        libc::signal(
            libc::SIGTERM,
            handle_shutdown_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGINT,
            handle_shutdown_signal as *const () as libc::sighandler_t,
        );
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    let _ = std::thread::Builder::new()
        .name("shutdown-watch".into())
        .spawn(move || {
            while !SHUTDOWN.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = tx.send(());
        });
    let _ = rx.await;
}

fn normalize_authority(host: &str, default_port: u16) -> Option<String> {
    let host = host.parse::<axum::http::uri::Authority>().ok()?;
    if host.as_str().contains('@') {
        return None;
    }
    let name = host.host().to_ascii_lowercase();
    if host.port_u16() == Some(default_port) {
        Some(name)
    } else {
        Some(host.to_string().to_ascii_lowercase())
    }
}
fn trusted_tv_origin(base: &str, origin: &str) -> bool {
    origin == base
        || matches!(
            origin,
            "http://localhost"
                | "https://localhost"
                | "http://msx.benzac.de"
                | "https://msx.benzac.de"
        )
}
fn cache_control(path: &str, status: StatusCode) -> Option<&'static str> {
    if path.starts_with("/msx/vendor/") {
        status
            .is_success()
            .then_some("public, max-age=604800, immutable")
    } else if path.starts_with("/msx/")
        || path == "/tv"
        || path == "/tv/"
        || path == "/tv/sw.js"
        || path == "/tv/manifest.webmanifest"
        || path.starts_with("/tv/api/")
    {
        Some("no-store")
    } else if status.is_success()
        && (path.starts_with("/media/poster/")
            || path.starts_with("/media/backdrop/")
            || path.starts_with("/media/show-poster/"))
    {
        // A TMDB fetch can change this artwork at the same URL, so the client
        // must revalidate. The file server answers with 304 when nothing changed.
        Some("private, no-cache")
    } else if status.is_success()
        && (path == "/tv/logo.png"
            || path == "/tv/logo-mark.png"
            || path == "/tv/icon-192.png"
            || path == "/tv/icon-512.png"
            || path.starts_with("/media/album-preview/")
            || path.starts_with("/media/cast/")
            || path.starts_with("/media/thumbnail/")
            || path.starts_with("/media/photo/"))
    {
        Some("private, max-age=86400")
    } else {
        None
    }
}
async fn guard_host(State(app): App, request: Request, next: Next) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    if host
        .and_then(|h| normalize_authority(h, app.default_port))
        .as_ref()
        != Some(&app.authority)
    {
        return StatusCode::MISDIRECTED_REQUEST.into_response();
    }
    if let Some(origin) = request.headers().get(header::ORIGIN) {
        let origin = origin.to_str().unwrap_or("");
        let private = request.uri().path().starts_with("/settings")
            || request.uri().path().starts_with("/mcp/")
            || request.uri().path().starts_with("/msx/ask-session");
        if !(if private {
            origin == app.base
        } else {
            trusted_tv_origin(&app.base, origin)
        }) {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let path = request.uri().path().to_owned();
    let mut response = next.run(request).await;
    if let Some(value) = cache_control(&path, response.status()) {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
    }
    response
}

async fn start(State(app): App) -> Json<Value> {
    Json(json!({
        "name": "BuiMediaCave",
        "version": env!("CARGO_PKG_VERSION"),
        "parameter": format!("menu:{}/msx/menu.json?platform={{PLATFORM}}", app.base),
    }))
}

async fn menu(State(app): App, Query(query): Query<MenuQuery>) -> ApiResult<Json<Value>> {
    let shield = matches!(query.platform.as_deref(), Some("android" | "firetv"));
    let params = if shield {
        "player=html5x&shield=true"
    } else {
        "player=html5x"
    };
    let mut menu = vec![
        json!({
            "label": "Home",
            "icon": "home",
            "focus": true,
            "execute": true,
            "data": format!("{}/msx/home.json?{params}", app.base)
        }),
        json!({
            "label": "Movies",
            "icon": "movie",
            "data": format!("{}/msx/movies.json?{params}&all=true", app.base)
        }),
    ];
    if shield {
        menu.push(json!({
            "label": "Movies in VLC",
            "icon": "movie",
            "data": format!("{}/msx/movies.json?player=vlc", app.base)
        }));
    }
    if app.series.is_some() {
        menu.push(json!({"label":"TV Shows","icon":"live-tv","data":format!("{}/msx/shows.json?{params}",app.base)}));
    }
    if !app.library.albums.is_empty() || app.personal.contains_key("photo") {
        menu.push(json!({
            "label": "Photos",
            "icon": "photo",
            "data": format!("{}/msx/albums.json?shield={shield}", app.base)
        }));
    }
    if app.personal.contains_key("home") || app.personal.contains_key("misc") {
        menu.push(json!({"label":"Home videos","icon":"videocam","data":format!("{}/msx/home-videos.json?shield={shield}",app.base)}));
    }
    menu.push(json!({
        "label": "Ask MediaCave",
        "icon": "mic",
        "data": format!("request:interaction:{}@{}/msx/ask-plugin.html", if shield {"shield"} else {"tv"}, app.base)
    }));
    Ok(Json(json!({
        "headline": format!("{{ico:{PLEX_GOLD}:play-circle-filled}} {{col:{PLEX_GOLD}}}Media{{col}}Cave"),
        "menu": menu
    })))
}

async fn movie_sort_page(State(app): App, Query(query): Query<PlayerQuery>) -> Json<Value> {
    let items = [
        MovieSort::Title,
        MovieSort::Reverse,
        MovieSort::Newest,
        MovieSort::Oldest,
        MovieSort::Recent,
        MovieSort::First,
    ]
    .into_iter()
    .map(|sort| {
        let active = sort == query.sort;
        json!({
            "title": sort.option().1,
            "icon": if active { "check" } else { "sort" },
            "color": if active { PLEX_CTA } else { PLEX_SURFACE },
            "action": format!("content:{}", query.movie_list_url(&app.base, sort)),
        })
    })
    .collect();
    Json(page("Sort movies", items))
}

async fn movies_page(State(app): App, Query(query): Query<PlayerQuery>) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let db = app.database();
        let entries = catalog::movie_summaries(&db, &app.profile).map_err(internal)?;
        type MovieDisplay = (Option<(&'static str, PathBuf)>, bool);
        let mut display: BTreeMap<String, MovieDisplay> = BTreeMap::new();
        if app.film.is_some() {
            let mut stmt = db.prepare(
                "SELECT id,
                        coalesce(json_extract(assets, '$.poster'), CASE WHEN json_extract(assets,'$.tmdb_poster') IS NOT NULL THEN 'primary.jpg' END),
                        coalesce(json_extract(assets, '$.backdrop'), CASE WHEN json_extract(assets,'$.tmdb_backdrop') IS NOT NULL THEN 'backdrop.jpg' END),
                        json_extract(assets, '$.subtitles') != '{}' OR EXISTS(SELECT 1 FROM fetched_subtitles fs WHERE fs.movie_id=film_assets.id)
                 FROM film_assets WHERE json_extract(assets, '$.series') IS NULL"
            ).map_err(internal)?;
            let rows = stmt
                .query_map([], |r| {
                    let poster = r
                        .get::<_, Option<String>>(1)?
                        .map(|p| ("poster", PathBuf::from(p)));
                    let backdrop = r
                        .get::<_, Option<String>>(2)?
                        .map(|b| ("backdrop", PathBuf::from(b)));
                    Ok((
                        r.get::<_, String>(0)?,
                        (poster.or(backdrop), r.get::<_, bool>(3)?),
                    ))
                })
                .map_err(internal)?;
            for row in rows {
                let (id, data) = row.map_err(internal)?;
                display.insert(id, data);
            }
        }
        for (id, files) in &app.library.movies {
            let art = files
                .poster
                .clone()
                .map(|p| ("poster", p))
                .or_else(|| files.backdrop.clone().map(|b| ("backdrop", b)));
            display.insert(id.clone(), (art, !files.subtitles.is_empty()));
        }
        const RANGE_SIZE: usize = 120;
        let mut movies: Vec<_> = entries
            .into_iter()
            .filter(|entry| {
                query.all
                    || query.player != Player::Html5x
                    || display.get(&entry.id).is_some_and(|d| d.1)
            })
            .collect();
        let added = if matches!(query.sort, MovieSort::Recent | MovieSort::First) {
            let mut stmt = db
                .prepare("SELECT id, added_at, date(added_at,'unixepoch') FROM movie_added")
                .map_err(internal)?;
            stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    (r.get::<_, i64>(1)?, r.get::<_, String>(2)?),
                ))
            })
            .map_err(internal)?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()
            .map_err(internal)?
        } else {
            BTreeMap::new()
        };
        let movies_per_page = Grid::Movies.per_page(&db).map_err(internal)?;
        drop(db);
        let added_time = |entry: &catalog::MovieSummary| added.get(&entry.id).map(|a| a.0);
        match query.sort {
            MovieSort::Recent => movies.sort_by_key(|e| std::cmp::Reverse(added_time(e))),
            MovieSort::First => movies.sort_by_key(|e| (added_time(e).is_none(), added_time(e))),
            MovieSort::Title => {}
            MovieSort::Reverse => movies.reverse(),
            MovieSort::Newest => movies.sort_by_key(|e| std::cmp::Reverse(e.year)),
            MovieSort::Oldest => movies.sort_by_key(|e| (e.year.is_none(), e.year)),
        }
        let sort_tile = || {
            json!({
                "title": "Sort movies",
                "titleFooter": query.sort.option().1,
                "icon": "sort",
                "color": PLEX_PANEL,
                "action": format!("content:{}/msx/movie-sort.json?player={}&all={}&sort={}", app.base, query.navigation(), query.all, query.sort.option().0),
            })
        };
        let total = movies.len();
        let mut title = "Movies".to_owned();
        let mut visible = movies.as_slice();
        if let Some(index) = query.range {
            let start = index.checked_mul(RANGE_SIZE).ok_or(StatusCode::NOT_FOUND)?;
            if start >= total {
                return Err(StatusCode::NOT_FOUND);
            }
            let end = start.saturating_add(RANGE_SIZE).min(total);
            visible = &movies[start..end];
            title = format!("Movies {}–{end} of {total}", start + 1);
        } else if total > RANGE_SIZE {
            let range_label =
                |movie: &catalog::MovieSummary| query.sort.range_label(movie, added.get(&movie.id));
            let mut groups: Vec<_> = movies.chunks(RANGE_SIZE).enumerate().map(|(index, chunk)| {
                let start = index * RANGE_SIZE;
                json!({
                    "title": format!("{} – {}", range_label(&chunk[0]), range_label(&chunk[chunk.len()-1])),
                    "titleFooter": format!("Movies {}–{} of {total}", start + 1, start + chunk.len()),
                    "icon": "folder",
                    "action": format!("content:{}&range={index}", query.movie_list_url(&app.base, query.sort))
                })
            }).collect();
            groups.insert(0, sort_tile());
            return Ok(Json(page(&format!("Movies ({total})"), groups)));
        }
        let items: Vec<_> = visible.iter().map(|movie| {
            let footer = playback_footer(movie.playback.position_seconds, movie.playback.watched, movie.year);
            let mut item = json!({
                "title": movie.title,
                "titleFooter": footer,
                "action": format!("content:{}/msx/details/{}?player={}", app.base, movie.id, query.navigation()),
            });
            if let Some((_, date)) = added.get(&movie.id) {
                item["titleHeader"] = json!(format!("Added {date}"));
            }
            if let Some((kind, poster)) = display.get(&movie.id).and_then(|d| d.0.as_ref()) {
                item["image"] = json!(asset_url(&app, kind, &movie.id, poster));
            } else {
                item["icon"] = json!("movie");
            }
            apply_plex_progress(
                &mut item,
                movie.playback.position_seconds,
                movie.playback.duration_seconds,
                movie.playback.watched,
            );
            item
        }).collect();
        let mut posters = grid_page(&title, items, movies_per_page);
        posters["template"]["imageFiller"] = json!("fit");
        if total > 1 {
            posters["options"] = page("Movie options", vec![sort_tile()]);
        }
        Ok(Json(posters))
    })
}

pub(crate) fn playback_footer(position: f64, watched: bool, year: Option<u16>) -> String {
    let seconds = position.floor() as u64;
    if seconds >= 3600 {
        format!(
            "Resume at {}:{:02}:{:02}",
            seconds / 3600,
            (seconds / 60) % 60,
            seconds % 60
        )
    } else if seconds > 0 {
        format!("Resume at {}:{:02}", seconds / 60, seconds % 60)
    } else if watched {
        "Watched".into()
    } else {
        year.map_or_else(String::new, |y| y.to_string())
    }
}

async fn albums_page(State(app): App, Query(q): Query<PlayerQuery>) -> ApiResult<Json<Value>> {
    let mut items = app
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
    if app.personal.contains_key("photo") {
        items.insert(
            0,
            crate::personal::folder_tile(&app, "photo", "Photo folders", q.shield),
        );
    }
    photos_grid(&app, "Photo albums", items)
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
    photos_grid(&app, &album.title, items)
}

fn photos_grid(app: &Pilot, title: &str, items: Vec<Value>) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let count = Grid::Photos.per_page(&app.database()).map_err(internal)?;
        Ok(Json(grid_page(title, items, count)))
    })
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

pub(crate) fn grid_page(title: &str, items: Vec<Value>, per_page: u8) -> Value {
    let mut grid = page(title, items);
    grid["template"]["layout"] = json!(format!("0,0,3,{}", 24 / per_page));
    grid
}

pub(crate) fn page(title: &str, items: Vec<Value>) -> Value {
    json!({
        "type": "pages",
        "headline": title,
        "template": {
            "type": "separate",
            "layout": "0,0,3,2",
            "imageFiller": "cover",
            "color": PLEX_SURFACE,
            "round": true
        },
        "items": items
    })
}

async fn play(
    State(app): App,
    Path(id): Path<String>,
    Query(query): Query<PlayerQuery>,
) -> ApiResult<Json<Value>> {
    // The Shield's built-in web player has no decoder for some Dolby and DTS
    // formats and plays them silently. Send those titles to VLC, which passes
    // the audio through untouched.
    // A first probe of a large file on the NAS can be slow. Wait a short time
    // only, and play in the built-in player if the answer is late. The probe
    // continues in the background and saves its result for the next play.
    let player = if query.player == Player::Html5x && query.shield {
        let video = tokio::task::block_in_place(|| movie_files(&app, &id))?.video;
        let probe = tokio::spawn({
            let (app, id) = (app.clone(), id.clone());
            async move { crate::webui::probe_media(&app, &id, &video).await }
        });
        match tokio::time::timeout(std::time::Duration::from_secs(4), probe).await {
            Ok(Ok(Ok(info))) if crate::mediainfo::needs_external_audio(&info) => Player::Vlc,
            Ok(Ok(Err(status))) => return Err(status),
            _ => query.player,
        }
    } else {
        query.player
    };
    tokio::task::block_in_place(|| {
        let movie_file = movie_files(&app, &id)?;
        let session = Uuid::new_v4().simple().to_string();
        let mut db = app.database();
        let title = if let Some(entry) = catalog::entries(&db, &app.profile, Some(&id))
            .map_err(internal)?
            .pop()
        {
            entry.movie.title
        } else {
            db.query_row(
                "SELECT title FROM personal WHERE id=? AND kind='clip'",
                [&id],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(internal)?
            .ok_or(StatusCode::NOT_FOUND)?
        };
        let position =
            catalog::begin_playback(&mut db, &app.profile, &id, &session).map_err(internal)?;
        let file_url = asset_url(&app, "movie", &id, &movie_file.video);
        if player == Player::Vlc {
            let mut extra = json!({
                "title": title, "position": (position.max(0.0) * 1000.0).round().min(f64::from(i32::MAX)) as i32,
                "from_start": position == 0.0, "return_result": true
            });
            let mut result_path = format!("/msx/vlc-result/{id}/{session}");
            if let Some(mount) = &app.shield_series {
                let selected = match &query.subtitle {
                    Some(key) => movie_file.sidecars.get_key_value(key),
                    None => movie_file.sidecars.first_key_value(),
                };
                if let Some((_, track)) = selected {
                    extra["subtitles_location"] = json!(mount.join(&track.file));
                }
                if let Some(key) = &query.subtitle
                    && valid_track_key(key)
                {
                    result_path.push_str(&format!("?subtitle={key}"));
                }
            }
            return Ok(msx_action(json!({
            "action": format!("interaction:load:{}/msx/vlc.html", app.base),
            "data": {
                "resultPath": result_path,
                "launch": {
                    "id": session,
                    "uri": file_url,
                    "type": "video/*",
                    "component": {
                        "package": "org.videolan.vlc",
                        "class": "org.videolan.vlc.gui.video.VideoPlayerActivity"
                    },
                    "extra": extra
                }
            }
        } )));
        }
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
        if movie_file.series {
            properties.insert(
                "trigger:complete".into(),
                json!(format!(
                    "execute:{}/msx/complete/{id}/{session}?player={}{}",
                    app.base,
                    player.name(),
                    if query.shield { "&shield=true" } else { "" }
                )),
            );
        }
        let action = if player == Player::Html5x {
            properties.insert("button:content:icon".into(), json!("tune"));
            properties.insert(
                "button:content:action".into(),
                json!("panel:request:player:options"),
            );
            for (language, subtitle) in &movie_file.subtitles {
                properties.insert(
                    format!("html5x:subtitle:{language}:{}", subtitle.label),
                    json!(format!("{}/media/subtitle/{id}/{language}.vtt", app.base)),
                );
            }
            format!(
                "video:plugin:{}/msx/html5x.html?url={}",
                app.base,
                utf8_percent_encode(&file_url, NON_ALPHANUMERIC)
            )
        } else {
            format!("video:{file_url}")
        };
        Ok(msx_action(json!({
            "action": action,
            "data": { "id": id, "playerLabel": title, "properties": properties }
        })))
    })
}

async fn vlc_plugin() -> Html<&'static str> {
    Html(include_str!("msx/vlc.html"))
}

async fn html5x_plugin() -> Html<&'static str> {
    Html(include_str!("msx/html5x.html"))
}

#[derive(Deserialize)]
struct VlcResult {
    event: String,
    id: String,
    code: i32,
    extra: Option<VlcProgress>,
}

#[derive(Deserialize)]
struct VlcProgress {
    extra_position: Option<i64>,
    extra_duration: Option<i64>,
}

fn valid_track_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 32 && key.bytes().all(|c| c.is_ascii_lowercase() || c == b'-')
}

async fn vlc_result(
    State(app): App,
    Path((id, session)): Path<(String, String)>,
    Query(query): Query<PlayerQuery>,
    Json(result): Json<VlcResult>,
) -> ApiResult<Response> {
    tokio::task::block_in_place(|| {
        if result.event != "app:result" || result.id != session {
            return Err(StatusCode::BAD_REQUEST);
        }
        if result.code == -1
            && let Some(VlcProgress {
                extra_position: Some(position),
                extra_duration: Some(duration),
            }) = result.extra
            && position >= 0
            && duration >= 0
        {
            let ended = if duration == 0 {
                position == 0
            } else {
                position >= duration
            };
            if duration > 0 || ended {
                let db = app.database();
                let saved = catalog::save_playback(
                    &db,
                    &app.profile,
                    &id,
                    &session,
                    position.min(duration) as f64 / 1000.0,
                    (duration > 0).then_some(duration as f64 / 1000.0),
                    ended,
                )
                .map_err(internal)?;
                if saved
                    && ended
                    && let Some(next) = crate::series::next(&db, &id)?
                {
                    let suffix = query
                        .subtitle
                        .filter(|key| valid_track_key(key))
                        .map(|key| format!("&subtitle={key}"))
                        .unwrap_or_default();
                    return Ok(Json(
                    json!({"action": format!("execute:{}/msx/play/{next}?player=vlc{suffix}", app.base)}),
                )
                .into_response());
                }
            }
        }
        Ok(StatusCode::NO_CONTENT.into_response())
    })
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

async fn complete(
    State(app): App,
    Path((id, session)): Path<(String, String)>,
    Query(query): Query<PlayerQuery>,
) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let db = app.database();
        if !is_episode(&db, &id)? {
            return Err(StatusCode::NOT_FOUND);
        }
        let saved = db
            .execute(
                "UPDATE playback SET watched=1,position=0,session=''
             WHERE profile=?1 AND movie=?2 AND session IN (?3,'ended:'||?3)",
                rusqlite::params![app.profile, id, session],
            )
            .map_err(internal)?
            > 0;
        let action = if !saved {
            "[]".into()
        } else if let Some(next) = crate::series::next(&db, &id)? {
            format!(
                "execute:{}/msx/play/{next}?player={}",
                app.base,
                query.navigation()
            )
        } else {
            "player:stop".into()
        };
        Ok(msx_action(json!({"action":action})))
    })
}

pub(crate) fn is_episode(db: &Connection, id: &str) -> ApiResult<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM movies WHERE id=?1 AND json_extract(metadata,'$.series') IS NOT NULL)", [id], |row| row.get(0)).map_err(internal)
}

async fn progress(
    State(app): App,
    Path((id, session)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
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
                let db = app.database();
                let ended = data.ended || position >= duration;
                if ended && is_episode(&db, &id)? {
                    db.execute(
                        "UPDATE playback SET watched=1,position=0,duration=?1,last_played=cast(unixepoch('subsec') * 1000 AS INTEGER),session='ended:'||session
                         WHERE profile=?2 AND movie=?3 AND session=?4",
                        rusqlite::params![duration, app.profile, id, session],
                    ).map_err(internal)?;
                    return Ok(msx_action(json!({"action":"[]"})));
                }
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
    })
}

pub(crate) fn msx_action(data: Value) -> Json<Value> {
    Json(json!({"response": {"status": 200, "text": "OK", "data": data}}))
}

pub(crate) fn asset_url(app: &Pilot, kind: &str, id: &str, path: &FsPath) -> String {
    format!(
        "{}/media/{kind}/{id}.{}",
        app.base,
        catalog::extension(path)
    )
}

fn merge_fetched_subtitles(
    app: &Pilot,
    fetched: Vec<(String, String, String)>,
    files: &mut catalog::MovieFiles,
) {
    for (lang, label, rel) in fetched {
        if !files.subtitles.contains_key(&lang)
            && let Ok(resolved) = crate::importer::resolve(&app.captions, FsPath::new(&rel))
        {
            files.subtitles.insert(
                lang,
                catalog::Subtitle {
                    label,
                    file: resolved,
                },
            );
        }
    }
}

fn load_fetched_subtitles(db: &Connection, id: &str) -> ApiResult<Vec<(String, String, String)>> {
    let mut stmt = db
        .prepare("SELECT lang, label, file FROM fetched_subtitles WHERE movie_id=?1")
        .map_err(internal)?;
    stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(internal)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(internal)
}

pub(crate) fn movie_files(app: &Pilot, id: &str) -> ApiResult<catalog::MovieFiles> {
    if let Some(files) = app.library.movies.get(id) {
        let mut files = files.clone();
        let fetched = load_fetched_subtitles(&app.database(), id)?;
        merge_fetched_subtitles(app, fetched, &mut files);
        return Ok(files);
    }

    if id.starts_with("personal-") {
        return crate::personal::clip(app, id);
    }
    let (assets, fetched): (String, Vec<(String, String, String)>) = {
        let db = app.database();
        let assets: String = db
            .query_row("SELECT assets FROM film_assets WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .optional()
            .map_err(internal)?
            .ok_or(StatusCode::NOT_FOUND)?;
        let fetched = load_fetched_subtitles(&db, id)?;
        (assets, fetched)
    };
    let mut files: catalog::MovieFiles = serde_json::from_str(&assets).map_err(internal)?;
    let root = if files.series { &app.series } else { &app.film }
        .as_ref()
        .ok_or(StatusCode::NOT_FOUND)?;
    files.video = crate::importer::resolve(root, &files.video)?;
    files.poster = files
        .poster
        .and_then(|p| crate::importer::resolve(root, &p).ok());
    files.backdrop = files
        .backdrop
        .and_then(|p| crate::importer::resolve(root, &p).ok());
    if files.poster.is_none()
        && let Some(p) = files
            .tmdb_poster
            .as_deref()
            .filter(|p| tmdb::valid_image_path(p))
    {
        files.poster = Some(tmdb::cache_file(&app.artwork, ImageKind::Poster, p));
    }
    if files.backdrop.is_none()
        && let Some(b) = files
            .tmdb_backdrop
            .as_deref()
            .filter(|p| tmdb::valid_image_path(p))
    {
        files.backdrop = Some(tmdb::cache_file(&app.artwork, ImageKind::Backdrop, b));
    }
    files.subtitles.retain(|_, t| {
        if let Ok(p) = crate::importer::resolve(&app.captions, &t.file) {
            t.file = p;
            true
        } else {
            false
        }
    });
    merge_fetched_subtitles(app, fetched, &mut files);
    Ok(files)
}

fn vtt_to_srt(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut blocks: Vec<String> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    let flush = |cur: &mut Vec<&str>, out: &mut Vec<String>| {
        if cur.is_empty() {
            return;
        }
        let has_arrow = cur.iter().any(|l| l.contains("-->"));
        if has_arrow {
            let mut lines: Vec<String> = Vec::new();
            let mut started = false;
            for line in cur.iter() {
                if !started {
                    if let Some((a, b)) = line.split_once("-->") {
                        started = true;
                        let start = a.trim().replace('.', ",");
                        let end_part = b.split_whitespace().next().unwrap_or("").replace('.', ",");
                        let fix = |t: String| {
                            if t.matches(':').count() == 1 {
                                format!("00:{t}")
                            } else {
                                t
                            }
                        };
                        lines.push(format!("{} --> {}", fix(start), fix(end_part)));
                    }
                } else {
                    lines.push((*line).to_owned());
                }
            }
            if lines.len() >= 2 {
                out.push(format!("{}\n{}", out.len() + 1, lines.join("\n")));
            }
        }
        cur.clear();
    };
    for line in normalized.lines() {
        if line.trim().is_empty() {
            flush(&mut current, &mut blocks);
        } else {
            current.push(line);
        }
    }
    flush(&mut current, &mut blocks);
    blocks.join("\n\n") + "\n"
}

async fn movie_file(
    State(app): App,
    Path(file): Path<String>,
    req: Request,
) -> ApiResult<Response> {
    let (id, ext) = file.rsplit_once('.').ok_or(StatusCode::NOT_FOUND)?;
    let movie = tokio::task::block_in_place(|| movie_files(&app, id))?;
    if ext.eq_ignore_ascii_case("srt") {
        let track = ["da", "en", "vi"]
            .iter()
            .find_map(|lang| movie.subtitles.get(*lang))
            .or_else(|| movie.subtitles.values().next())
            .ok_or(StatusCode::NOT_FOUND)?;
        let size = tokio::fs::metadata(&track.file)
            .await
            .map_err(internal)?
            .len();
        if size > 2 * 1024 * 1024 {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        let text = tokio::fs::read_to_string(&track.file)
            .await
            .map_err(internal)?;
        let text = text.trim_start_matches('\u{feff}');
        let srt = if catalog::extension(&track.file) == "vtt" {
            vtt_to_srt(text)
        } else {
            text.to_owned()
        };
        return Ok((
            [(header::CONTENT_TYPE, "application/x-subrip; charset=utf-8")],
            srt,
        )
            .into_response());
    }
    serve_asset(&file, &movie.video, req).await
}

async fn subtitle_file(
    State(app): App,
    Path((id, file)): Path<(String, String)>,
) -> ApiResult<Response> {
    let language = file.strip_suffix(".vtt").ok_or(StatusCode::NOT_FOUND)?;
    let files = tokio::task::block_in_place(|| movie_files(&app, &id))?;
    let track = files.subtitles.get(language).ok_or(StatusCode::NOT_FOUND)?;
    let size = tokio::fs::metadata(&track.file)
        .await
        .map_err(internal)?
        .len();
    if size > 2 * 1024 * 1024 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let text = tokio::fs::read_to_string(&track.file)
        .await
        .map_err(internal)?;
    let text = text.trim_start_matches('\u{feff}');
    let vtt = if catalog::extension(&track.file) == "srt" {
        srt_to_vtt(text)
    } else {
        text.to_owned()
    };
    Ok(([(header::CONTENT_TYPE, "text/vtt; charset=utf-8")], vtt).into_response())
}

fn srt_to_vtt(text: &str) -> String {
    let mut vtt = String::from("WEBVTT\n\n");
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    for line in normalized.lines() {
        static TIMING: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"^\s*(\d+):(\d{2}):(\d{2})[,.](\d{3})\s*-->\s*(\d+):(\d{2}):(\d{2})[,.](\d{3})(.*)$").unwrap()
        });
        if let Some(t) = TIMING.captures(line) {
            vtt.push_str(&format!(
                "{:0>2}:{}:{}.{} --> {:0>2}:{}:{}.{}{}",
                &t[1], &t[2], &t[3], &t[4], &t[5], &t[6], &t[7], &t[8], &t[9]
            ));
        } else {
            vtt.push_str(line);
        }
        vtt.push('\n');
    }
    vtt
}

async fn poster_file(
    State(app): App,
    Path(file): Path<String>,
    req: Request,
) -> ApiResult<Response> {
    artwork_file(app, file, ImageKind::Poster, req).await
}

async fn backdrop_file(
    State(app): App,
    Path(file): Path<String>,
    req: Request,
) -> ApiResult<Response> {
    artwork_file(app, file, ImageKind::Backdrop, req).await
}

/// Serves a TMDB cast portrait. The file name is the TMDB profile path
/// without its leading slash, such as `abc123.jpg`.
async fn cast_file(State(app): App, Path(file): Path<String>, req: Request) -> ApiResult<Response> {
    let tmdb_path = format!("/{file}");
    if !file.ends_with(".jpg") || !tmdb::valid_image_path(&tmdb_path) {
        return Err(StatusCode::NOT_FOUND);
    }
    let cache = tmdb::cache_file(&app.artwork, ImageKind::Profile, &tmdb_path);
    static PORTRAITS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    crate::personal::cached_jpeg(
        cache,
        &PORTRAITS,
        move |temp| tmdb::fetch_image(&tmdb_path, ImageKind::Profile, temp),
        req,
    )
    .await
}

fn artwork_path(app: &Pilot, id: &str, kind: ImageKind) -> ApiResult<(Option<String>, PathBuf)> {
    if let Some(files) = app.library.movies.get(id) {
        let path = match kind {
            ImageKind::Poster => &files.poster,
            ImageKind::Backdrop => &files.backdrop,
            ImageKind::Profile => return Err(StatusCode::NOT_FOUND),
        }
        .clone()
        .ok_or(StatusCode::NOT_FOUND)?;
        return Ok((None, path));
    }
    if id.starts_with("personal-") {
        return Err(StatusCode::NOT_FOUND);
    }
    let assets: String = app
        .database()
        .query_row("SELECT assets FROM film_assets WHERE id=?1", [id], |r| {
            r.get(0)
        })
        .optional()
        .map_err(internal)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let files: catalog::MovieFiles = serde_json::from_str(&assets).map_err(internal)?;
    let root = if files.series { &app.series } else { &app.film }
        .as_ref()
        .ok_or(StatusCode::NOT_FOUND)?;
    let (local_path, tmdb_path) = match kind {
        ImageKind::Poster => (files.poster, files.tmdb_poster),
        ImageKind::Backdrop => (files.backdrop, files.tmdb_backdrop),
        ImageKind::Profile => return Err(StatusCode::NOT_FOUND),
    };
    if let Some(local) = local_path
        && let Ok(resolved) = crate::importer::resolve(root, &local)
    {
        return Ok((None, resolved));
    }
    if let Some(tmdb_path) = tmdb_path
        && tmdb::valid_image_path(&tmdb_path)
    {
        let cache = tmdb::cache_file(&app.artwork, kind, &tmdb_path);
        return Ok((Some(tmdb_path), cache));
    }
    Err(StatusCode::NOT_FOUND)
}

async fn artwork_file(
    app: Arc<Pilot>,
    file: String,
    kind: ImageKind,
    req: Request,
) -> ApiResult<Response> {
    let (id, _) = file.rsplit_once('.').ok_or(StatusCode::NOT_FOUND)?;
    let (tmdb_path, image) = tokio::task::block_in_place(|| artwork_path(&app, id, kind))?;
    if let Some(tmdb_path) = tmdb_path {
        if !file.ends_with(".jpg") {
            return Err(StatusCode::NOT_FOUND);
        }
        static ARTWORK: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(6);
        return crate::personal::cached_jpeg(
            image,
            &ARTWORK,
            move |temp| tmdb::fetch_image(&tmdb_path, kind, temp),
            req,
        )
        .await;
    }
    serve_asset(&file, &image, req).await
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

pub(crate) async fn serve_asset(file: &str, path: &PathBuf, req: Request) -> ApiResult<Response> {
    if catalog::extension(FsPath::new(file)) != catalog::extension(path) {
        return Err(StatusCode::NOT_FOUND);
    }
    let response = ServeFile::new(path).try_call(req).await.map_err(internal)?;
    Ok(response.into_response())
}

pub(crate) fn internal(error: impl std::fmt::Display) -> StatusCode {
    eprintln!("Pilot request failed: {error}");
    StatusCode::INTERNAL_SERVER_ERROR
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_ports_and_long_resume() {
        assert_eq!(normalize_authority("NAS:80", 80).as_deref(), Some("nas"));
        assert_eq!(
            normalize_authority("[::1]:443", 443).as_deref(),
            Some("[::1]")
        );
        assert_eq!(
            normalize_authority("nas:8090", 80).as_deref(),
            Some("nas:8090")
        );
        assert_eq!(playback_footer(5405.9, false, None), "Resume at 1:30:05");
    }
    #[test]
    fn srt_with_short_hours_and_variable_whitespace() {
        assert_eq!(
            srt_to_vtt("1\r\n 0:00:03,000  -->\t1:02:04,050 align:start\r\nHej, ven"),
            "WEBVTT\n\n1\n00:00:03.000 --> 01:02:04.050 align:start\nHej, ven\n"
        );
    }
    #[test]
    fn cache_control_rules() {
        assert_eq!(
            cache_control("/msx/vendor/tvx-plugin.min.js", StatusCode::OK),
            Some("public, max-age=604800, immutable")
        );
        assert_eq!(
            cache_control("/msx/vendor/missing.js", StatusCode::NOT_FOUND),
            None
        );
        assert_eq!(
            cache_control("/msx/movies.json", StatusCode::OK),
            Some("no-store")
        );
        assert_eq!(cache_control("/tv", StatusCode::OK), Some("no-store"));
        assert_eq!(
            cache_control("/tv/api/bootstrap", StatusCode::OK),
            Some("no-store")
        );
        assert_eq!(
            cache_control("/media/poster/foo.jpg", StatusCode::OK),
            Some("private, no-cache")
        );
        assert_eq!(
            cache_control("/media/show-poster/show-1", StatusCode::OK),
            Some("private, no-cache")
        );
        assert_eq!(
            cache_control("/media/photo/foo.jpg", StatusCode::OK),
            Some("private, max-age=86400")
        );
        assert_eq!(
            cache_control("/media/poster/foo.jpg", StatusCode::NOT_FOUND),
            None
        );
        assert_eq!(cache_control("/media/movies/foo.mp4", StatusCode::OK), None);
    }
}
