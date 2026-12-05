use crate::{
    assistant, catalog, personal, series, subtitles_fetch,
    tv::{ApiResult, App, Pilot, asset_url, internal, is_episode, movie_files},
};
use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::Arc,
};

pub(crate) fn routes() -> Router<Arc<Pilot>> {
    Router::new()
        .route("/tv", get(index))
        .route("/tv/", get(index))
        .route("/tv/logo.png", get(logo_full))
        .route("/tv/logo-mark.png", get(logo_mark))
        .route("/tv/icon-192.png", get(icon_192))
        .route("/tv/icon-512.png", get(icon_512))
        .route("/tv/manifest.webmanifest", get(manifest))
        .route("/tv/sw.js", get(service_worker))
        .route("/tv/api/bootstrap", get(bootstrap))
        .route("/tv/api/movies", get(movies))
        .route("/tv/api/shows", get(shows))
        .route("/tv/api/shows/{id}", get(show_details))
        .route("/tv/api/details/{id}", get(details))
        .route("/tv/api/media-info/{id}", get(media_info))
        .route("/tv/api/prepare-subtitle/{id}", post(prepare_subtitle))
        .route("/tv/api/embedded-subtitle/{file}", get(embedded_subtitle))
        .route("/tv/api/progress/{id}", post(progress))
        .route("/tv/api/watched/{kind}/{id}", post(watched))
        .route("/tv/api/fetch-subtitles/{id}", post(fetch_subtitles))
        .route("/tv/api/tmdb-search", get(tmdb_search))
        .route("/tv/api/tmdb-thumb", get(tmdb_thumb))
        .route("/tv/api/fetch-tmdb/{id}", post(fetch_tmdb_movie))
        .route("/tv/api/shows/{id}/fetch-tmdb", post(fetch_tmdb_show))
        .route("/tv/api/ask", post(ask))
        .route("/tv/api/photos", get(photos))
        .route("/tv/api/home-videos", get(home_videos))
        .route("/tv/api/folders/{id}", get(folder))
        .route("/tv/api/albums/{id}", get(album))
}

async fn index() -> Html<&'static str> {
    Html(include_str!("tv/index.html"))
}

async fn logo_full() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/png")],
        include_bytes!("tv/logo.png").as_slice(),
    )
}

async fn logo_mark() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/png")],
        include_bytes!("tv/logo-mark.png").as_slice(),
    )
}

async fn icon_192() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/png")],
        include_bytes!("tv/icon-192.png").as_slice(),
    )
}

async fn icon_512() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/png")],
        include_bytes!("tv/icon-512.png").as_slice(),
    )
}

async fn manifest() -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "application/manifest+json; charset=utf-8",
        )],
        r##"{"name":"Bui’s Media Cave","short_name":"MediaCave","start_url":"/tv","scope":"/tv","display":"standalone","background_color":"#080a0f","theme_color":"#080a0f","icons":[{"src":"/tv/icon-192.png","sizes":"192x192","type":"image/png","purpose":"any maskable"},{"src":"/tv/icon-512.png","sizes":"512x512","type":"image/png","purpose":"any maskable"}]}"##,
    )
}

async fn service_worker() -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        "self.addEventListener('install',function(){self.skipWaiting();});self.addEventListener('activate',function(e){e.waitUntil(self.clients.claim());});self.addEventListener('fetch',function(e){if(e.request.method!=='GET')return;var u=new URL(e.request.url);if(u.pathname.indexOf('/media/')===0||u.pathname.indexOf('/tv/api/')===0)return;e.respondWith(fetch(e.request));});",
    )
}

struct MediaCard {
    movie: catalog::Movie,
    position: f64,
    duration: Option<f64>,
    watched: bool,
    poster: Option<String>,
    backdrop: Option<String>,
    added_at: i64,
    series: Option<Value>,
    has_subtitles: bool,
}

impl MediaCard {
    fn to_json(&self) -> Value {
        let han_viet_title = crate::hanviet::for_title(
            self.movie.original_title.as_deref(),
            self.movie.original_language.as_deref(),
        );
        let romanized_title = crate::romanize::for_title(
            self.movie.original_title.as_deref(),
            self.movie.original_language.as_deref(),
        );
        json!({
            "id": self.movie.id,
            "title": self.movie.title,
            "original_title": self.movie.original_title,
            "original_language": self.movie.original_language,
            "han_viet_title": han_viet_title,
            "romanized_title": romanized_title,
            "year": self.movie.year,
            "runtime_minutes": self.movie.runtime_minutes,
            "overview": self.movie.overview,
            "genres": self.movie.genres,
            "poster": self.poster,
            "backdrop": self.backdrop,
            "position": self.position,
            "duration": self.duration,
            "watched": self.watched,
            "added_at": self.added_at,
            "series": self.series,
            "has_subtitles": self.has_subtitles,
        })
    }
}

fn load_cards(
    app: &Pilot,
    db: &Connection,
    filter_sql: &str,
    order_sql: &str,
) -> ApiResult<Vec<MediaCard>> {
    let sql = format!(
        "SELECT m.metadata, coalesce(p.position,0), p.duration, coalesce(p.watched,0),
                coalesce(f.assets->>'poster', CASE WHEN f.assets->>'tmdb_poster' IS NOT NULL THEN 'primary.jpg' END),
                coalesce(f.assets->>'backdrop', CASE WHEN f.assets->>'tmdb_backdrop' IS NOT NULL THEN 'backdrop.jpg' END),
                s.id, s.poster IS NOT NULL, coalesce(a.added_at, 0),
                coalesce(json_extract(f.assets, '$.subtitles') != '{{}}', 0) OR EXISTS(SELECT 1 FROM fetched_subtitles fs WHERE fs.movie_id=m.id)
         FROM movies m
         LEFT JOIN playback p ON p.movie=m.id AND p.profile=?1
         LEFT JOIN movie_added a ON a.id=m.id
         LEFT JOIN film_assets f ON f.id=m.id
         LEFT JOIN shows s ON s.id=m.metadata->>'$.series.show_id'
         WHERE {filter_sql}
         ORDER BY {order_sql}"
    );
    let mut stmt = db.prepare(&sql).map_err(internal)?;
    let rows = stmt
        .query_map([&app.profile], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, Option<f64>>(2)?,
                r.get::<_, bool>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, bool>(7)?,
                r.get::<_, i64>(8)?,
                r.get::<_, bool>(9)?,
            ))
        })
        .map_err(internal)?;
    let mut cards = Vec::new();
    for row in rows {
        let (
            raw_meta,
            position,
            duration,
            watched,
            imported_poster,
            imported_backdrop,
            show_id,
            has_show_poster,
            added_at,
            imported_subs,
        ) = row.map_err(internal)?;
        let raw_val: Value = serde_json::from_str(&raw_meta).map_err(internal)?;
        let series_info = raw_val.get("series").filter(|v| !v.is_null()).cloned();
        let movie: catalog::Movie = serde_json::from_value(raw_val).map_err(internal)?;
        let pilot = app.library.movies.get(&movie.id);
        let backdrop = pilot
            .and_then(|files| files.backdrop.as_deref())
            .or_else(|| imported_backdrop.as_deref().map(std::path::Path::new))
            .map(|path| asset_url(app, "backdrop", &movie.id, path));
        let poster = pilot
            .and_then(|files| files.poster.as_deref())
            .or_else(|| imported_poster.as_deref().map(std::path::Path::new))
            .map(|path| asset_url(app, "poster", &movie.id, path))
            .or_else(|| {
                show_id
                    .filter(|_| has_show_poster)
                    .map(|sid| format!("{}/media/show-poster/{sid}", app.base))
            })
            .or_else(|| backdrop.clone());
        let has_subtitles =
            pilot.map_or(imported_subs, |f| !f.subtitles.is_empty() || imported_subs);
        cards.push(MediaCard {
            movie,
            position,
            duration,
            watched,
            poster,
            backdrop,
            added_at,
            series: series_info,
            has_subtitles,
        });
    }
    Ok(cards)
}

async fn bootstrap(State(app): App) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let db = app.database();
        let ai_status = assistant::status(&db).map_err(internal)?;
        let continuing = load_cards(
            &app,
            &db,
            "p.position >= 1 AND coalesce(p.watched,0)=0",
            "p.last_played DESC, m.metadata->>'title' COLLATE NOCASE, m.id LIMIT 12",
        )?;
        let recent = load_cards(
            &app,
            &db,
            "m.metadata->>'series' IS NULL",
            "a.added_at DESC, m.metadata->>'title' COLLATE NOCASE, m.id LIMIT 18",
        )?;
        let all_movies = load_cards(
            &app,
            &db,
            "m.metadata->>'series' IS NULL",
            "a.added_at DESC, m.metadata->>'title' COLLATE NOCASE, m.id",
        )?;
        let has_shows: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM movies WHERE json_extract(metadata,'$.series') IS NOT NULL)",
                [],
                |r| r.get(0),
            )
            .map_err(internal)?;

        let mut by_genre: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for card in &all_movies {
            for genre in &card.movie.genres {
                let list = by_genre.entry(genre.clone()).or_default();
                if list.len() < 12 {
                    list.push(card.to_json());
                }
            }
        }
        let mut genre_entries: Vec<(String, Vec<Value>)> = by_genre
            .into_iter()
            .filter(|(_, items)| items.len() >= 2)
            .collect();
        genre_entries.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        let genre_shelves: Vec<Value> = genre_entries
            .into_iter()
            .take(4)
            .map(|(genre, items)| json!({ "title": genre, "items": items }))
            .collect();

        let featured = continuing
            .first()
            .or_else(|| recent.first())
            .map(MediaCard::to_json);
        let client_display = crate::settings::tv_display(&db).map_err(internal)?;

        Ok(Json(json!({
            "base": app.base,
            "version": env!("CARGO_PKG_VERSION"),
            "ai_enabled": ai_status["has_key"],
            "ai_provider": ai_status["provider"],
            "client_display": client_display,
            "sections": {
                "shows": has_shows,
                "photos": !app.library.albums.is_empty() || app.personal.contains_key("photo"),
                "home_videos": app.personal.contains_key("home") || app.personal.contains_key("misc"),
            },
            "featured": featured,
            "continuing": continuing.iter().map(MediaCard::to_json).collect::<Vec<_>>(),
            "recent": recent.iter().map(MediaCard::to_json).collect::<Vec<_>>(),
            "genre_shelves": genre_shelves,
        })))
    })
}

#[derive(Default, Deserialize)]
struct MoviesQuery {
    #[serde(default)]
    sort: String,
    #[serde(default)]
    q: String,
}

async fn movies(State(app): App, Query(query): Query<MoviesQuery>) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let db = app.database();
        let mut cards = load_cards(
            &app,
            &db,
            "m.metadata->>'series' IS NULL",
            "m.metadata->>'title' COLLATE NOCASE, m.id",
        )?;
        match query.sort.as_str() {
            "reverse" => cards.reverse(),
            "newest" => cards.sort_by_key(|c| std::cmp::Reverse(c.movie.year)),
            "oldest" => cards.sort_by_key(|c| (c.movie.year.is_none(), c.movie.year)),
            "recent" => cards.sort_by_key(|c| std::cmp::Reverse(c.added_at)),
            "first" => cards.sort_by_key(|c| c.added_at),
            _ => {}
        }
        let needle = query.q.trim().to_ascii_lowercase();
        if !needle.is_empty() {
            cards.retain(|c| {
                c.movie.title.to_ascii_lowercase().contains(&needle)
                    || c.movie
                        .genres
                        .iter()
                        .any(|g| g.to_ascii_lowercase().contains(&needle))
                    || c.movie.has_actor(&needle)
            });
        }
        Ok(Json(json!({
            "items": cards.iter().map(MediaCard::to_json).collect::<Vec<_>>()
        })))
    })
}

async fn shows(State(app): App) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let db = app.database();
        let mut stmt = db
            .prepare(
                "SELECT s.id, s.metadata, s.poster IS NOT NULL,
                        count(m.id),
                        coalesce(sum(coalesce(p.watched,0)),0),
                        count(DISTINCT json_extract(m.metadata,'$.series.season'))
                 FROM shows s
                 JOIN movies m ON json_extract(m.metadata,'$.series.show_id')=s.id
                 LEFT JOIN playback p ON p.movie=m.id AND p.profile=?1
                 GROUP BY s.id
                 ORDER BY coalesce(json_extract(s.metadata,'$.title'), s.id) COLLATE NOCASE",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map([&app.profile], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, bool>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })
            .map_err(internal)?;
        let mut items = Vec::new();
        for row in rows {
            let (id, meta_raw, has_poster, episode_count, watched_count, season_count) =
                row.map_err(internal)?;
            let meta: catalog::Movie = serde_json::from_str(&meta_raw).map_err(internal)?;
            let han_viet_title = crate::hanviet::for_title(
                meta.original_title.as_deref(),
                meta.original_language.as_deref(),
            );
            let romanized_title = crate::romanize::for_title(
                meta.original_title.as_deref(),
                meta.original_language.as_deref(),
            );
            items.push(json!({
                "id": id,
                "title": meta.title,
                "original_title": meta.original_title,
                "original_language": meta.original_language,
                "han_viet_title": han_viet_title,
                "romanized_title": romanized_title,
                "year": meta.year,
                "overview": meta.overview,
                "genres": meta.genres,
                "poster": has_poster.then(|| format!("{}/media/show-poster/{id}", app.base)),
                "episode_count": episode_count,
                "watched_count": watched_count,
                "season_count": season_count,
            }));
        }
        Ok(Json(json!({ "items": items })))
    })
}

async fn show_details(State(app): App, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let db = app.database();
        let (meta_raw, has_poster): (String, bool) = db
            .query_row(
                "SELECT metadata, poster IS NOT NULL FROM shows WHERE id=?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(internal)?
            .ok_or(StatusCode::NOT_FOUND)?;
        let meta: catalog::Movie = serde_json::from_str(&meta_raw).map_err(internal)?;
        let mut stmt = db
            .prepare(
                "SELECT m.id, json_extract(m.metadata,'$.series.season'), json_extract(m.metadata,'$.series.episode'),
                        json_extract(m.metadata,'$.title'), coalesce(p.position,0), p.duration, coalesce(p.watched,0),
                        (json_extract(f.assets,'$.subtitles') != '{}'
                         OR EXISTS(SELECT 1 FROM fetched_subtitles fs WHERE fs.movie_id=m.id))
                 FROM movies m
                 JOIN film_assets f USING(id)
                 LEFT JOIN playback p ON p.movie=m.id AND p.profile=?1
                 WHERE json_extract(m.metadata,'$.series.show_id')=?2
                 ORDER BY 2, 3, m.id",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map((&app.profile, &id), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, u32>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, f64>(4)?,
                    r.get::<_, Option<f64>>(5)?,
                    r.get::<_, bool>(6)?,
                    r.get::<_, bool>(7)?,
                ))
            })
            .map_err(internal)?;
        let mut seasons: BTreeMap<u32, Vec<Value>> = BTreeMap::new();
        for row in rows {
            let (ep_id, season, episode, title, position, duration, watched, has_subtitles) =
                row.map_err(internal)?;
            seasons.entry(season).or_default().push(json!({
                "id": ep_id,
                "season": season,
                "episode": episode,
                "title": title,
                "position": position,
                "duration": duration,
                "watched": watched,
                "has_subtitles": has_subtitles,
            }));
        }
        let seasons_json: Vec<Value> = seasons
            .into_iter()
            .map(|(season, episodes)| json!({ "season": season, "episodes": episodes }))
            .collect();
        let folder_name = crate::importer::tmdb::show_folder_name(&db, &id);
        let han_viet_title = crate::hanviet::for_title(
            meta.original_title.as_deref(),
            meta.original_language.as_deref(),
        );
        let romanized_title = crate::romanize::for_title(
            meta.original_title.as_deref(),
            meta.original_language.as_deref(),
        );
        Ok(Json(json!({
            "id": id,
            "title": meta.title,
            "folder_name": folder_name,
            "original_title": meta.original_title,
            "original_language": meta.original_language,
            "han_viet_title": han_viet_title,
            "romanized_title": romanized_title,
            "year": meta.year,
            "overview": meta.overview,
            "genres": meta.genres,
            "poster": has_poster.then(|| format!("{}/media/show-poster/{id}", app.base)),
            "seasons": seasons_json,
        })))
    })
}

fn build_subtitles_list(app: &Pilot, files: &catalog::MovieFiles, id: &str) -> Vec<Value> {
    files
        .subtitles
        .iter()
        .map(|(lang, track)| {
            let shield_path = if files.series {
                app.shield_series
                    .as_ref()
                    .and_then(|mount| files.sidecars.get(lang).map(|sc| mount.join(&sc.file)))
                    .map(|p| p.to_string_lossy().into_owned())
            } else {
                None
            };
            json!({
                "lang": lang,
                "label": track.label,
                "url": format!("{}/media/subtitle/{id}/{lang}.vtt", app.base),
                "shield_path": shield_path,
            })
        })
        .collect()
}

static PROBES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
static SUBTITLE_EXTRACTIONS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

async fn media_info(State(app): App, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let video = tokio::task::block_in_place(|| movie_files(&app, &id))?.video;
    Ok(Json(probe_media(&app, &id, &video).await?))
}

pub(crate) async fn probe_media(
    app: &Pilot,
    id: &str,
    video: &std::path::Path,
) -> ApiResult<Value> {
    let meta = tokio::fs::metadata(video)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let size = meta.len() as i64;
    use std::os::unix::fs::MetadataExt;
    let mtime = meta
        .mtime()
        .saturating_mul(1_000_000_000)
        .saturating_add(meta.mtime_nsec());
    let cached: Option<String> = tokio::task::block_in_place(|| {
        app.database()
            .query_row(
                "SELECT info FROM media_probe WHERE movie_id=?1 AND size=?2 AND mtime=?3",
                params![id, size, mtime],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    });
    if let Some(info) = cached.and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
        return Ok(info);
    }
    let permit = PROBES
        .acquire()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let video = video.to_owned();
    let probed = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        crate::mediainfo::probe(&video)
    })
    .await
    .map_err(internal)?;
    match probed {
        Ok(info) => {
            tokio::task::block_in_place(|| {
                let _ = app.database().execute(
                    "INSERT OR REPLACE INTO media_probe(movie_id,size,mtime,info) VALUES(?1,?2,?3,?4)",
                    params![id, size, mtime, info.to_string()],
                );
            });
            Ok(info)
        }
        Err(e) => {
            eprintln!("Media info for {id}: {e}");
            Ok(json!({"error": "Could not read media info."}))
        }
    }
}

#[derive(Default, Deserialize)]
struct PrepareQuery {
    /// The Shield sends this. It plays Dolby and DTS audio in VLC, and VLC
    /// reads the subtitles in the file itself.
    #[serde(default)]
    shield: bool,
}

async fn prepare_subtitle(
    State(app): App,
    Path(id): Path<String>,
    Query(query): Query<PrepareQuery>,
) -> ApiResult<Json<Value>> {
    let video = tokio::task::block_in_place(|| movie_files(&app, &id))?.video;
    let info = probe_media(&app, &id, &video).await?;
    let image_subtitle = crate::mediainfo::has_matching_image_subtitle(&info);
    let unsupported_audio = crate::mediainfo::needs_external_audio(&info);
    if query.shield && unsupported_audio {
        // Skip the subtitle extraction. The Shield opens VLC at once.
        return Ok(Json(json!({
            "subtitle": null,
            "image_subtitle": image_subtitle,
            "unsupported_audio": true,
        })));
    }
    let Some((lang, index)) = crate::mediainfo::preferred_srt(&info) else {
        return Ok(Json(json!({
            "subtitle": null,
            "image_subtitle": image_subtitle,
            "unsupported_audio": unsupported_audio,
        })));
    };
    let permit = SUBTITLE_EXTRACTIONS.acquire().await.map_err(internal)?;
    let captions = app.captions.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        crate::mediainfo::cache_srt(&video, index, &captions)
    })
    .await
    .map_err(internal)?;
    match result {
        Ok(file) => {
            let label = format!("{} (from video)", subtitles_fetch::label_for(lang));
            let rel = format!("embedded/{file}");
            let subtitles = tokio::task::block_in_place(|| -> ApiResult<Vec<Value>> {
                if !id.starts_with("personal-") {
                    let _ = app.database().execute(
                        "INSERT INTO fetched_subtitles(movie_id, lang, label, file) VALUES(?1,?2,?3,?4)
                         ON CONFLICT(movie_id, lang) DO UPDATE SET label=excluded.label, file=excluded.file
                         WHERE file LIKE 'embedded/%'",
                        params![&id, lang, &label, &rel],
                    );
                }
                let files = movie_files(&app, &id)?;
                Ok(build_subtitles_list(&app, &files, &id))
            })?;
            Ok(Json(json!({
                "image_subtitle": image_subtitle,
                "unsupported_audio": unsupported_audio,
                "subtitle": {
                    "lang": lang,
                    "label": label,
                    "url": format!("/tv/api/embedded-subtitle/{file}"),
                },
                "subtitles": subtitles,
            })))
        }
        Err(e) => {
            eprintln!("Prepare subtitle for {id}: {e}");
            Ok(Json(json!({
                "subtitle": null,
                "image_subtitle": image_subtitle,
                "unsupported_audio": unsupported_audio,
            })))
        }
    }
}

async fn embedded_subtitle(
    State(app): App,
    Path(file): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let hash = file.strip_suffix(".vtt").ok_or(StatusCode::NOT_FOUND)?;
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(StatusCode::NOT_FOUND);
    }
    let path = crate::mediainfo::embedded_dir(&app.captions).join(file);
    let text = tokio::fs::read_to_string(path)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    Ok(([(header::CONTENT_TYPE, "text/vtt; charset=utf-8")], text))
}

async fn details(State(app): App, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let files = movie_files(&app, &id)?;
        let db = app.database();
        let entry = catalog::entries(&db, &app.profile, Some(&id))
            .map_err(internal)?
            .pop()
            .ok_or(StatusCode::NOT_FOUND)?;
        let series_info: Option<Value> = db
            .query_row(
                "SELECT json_extract(metadata, '$.series') FROM movies WHERE id=?1",
                [&id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(internal)?
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok());
        let next_episode = if let Some(next_id) = series::next(&db, &id)? {
            db.query_row(
                "SELECT json_extract(metadata,'$.title'),
                        json_extract(metadata,'$.series.season'),
                        json_extract(metadata,'$.series.episode')
                 FROM movies WHERE id=?1",
                [&next_id],
                |r| {
                    Ok(json!({
                        "id": next_id,
                        "title": r.get::<_, String>(0)?,
                        "season": r.get::<_, u32>(1)?,
                        "episode": r.get::<_, u32>(2)?,
                    }))
                },
            )
            .optional()
            .map_err(internal)?
        } else {
            None
        };
        let cached_media_info: Option<Value> = db
            .query_row(
                "SELECT info FROM media_probe WHERE movie_id=?1",
                [&id],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok());
        drop(db);

        let poster_url = files
            .poster
            .as_ref()
            .map(|p| asset_url(&app, "poster", &id, p));
        let backdrop_url = files
            .backdrop
            .as_ref()
            .map(|p| asset_url(&app, "backdrop", &id, p));
        let video_url = asset_url(&app, "movie", &id, &files.video);
        let file_name = files
            .video
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let ext = catalog::extension(&files.video);
        let container = match ext.as_str() {
            "mkv" => "Matroska / WebM",
            "mp4" | "m4v" => "MP4 / QuickTime",
            "webm" => "WebM",
            other => other,
        };
        let file_size_bytes = std::fs::metadata(&files.video).ok().map(|m| m.len());
        let subtitles = build_subtitles_list(&app, &files, &id);

        let han_viet_title = crate::hanviet::for_title(
            entry.movie.original_title.as_deref(),
            entry.movie.original_language.as_deref(),
        );
        let romanized_title = crate::romanize::for_title(
            entry.movie.original_title.as_deref(),
            entry.movie.original_language.as_deref(),
        );
        Ok(Json(json!({
            "id": entry.movie.id,
            "title": entry.movie.title,
            "original_title": entry.movie.original_title,
            "original_language": entry.movie.original_language,
            "han_viet_title": han_viet_title,
            "romanized_title": romanized_title,
            "year": entry.movie.year,
            "runtime_minutes": entry.movie.runtime_minutes,
            "overview": entry.movie.overview,
            "director": entry.movie.director,
            "genres": entry.movie.genres,
            "cast": entry.movie.cast,
            "cast_photos": entry.movie.cast_photos,
            "series": series_info,
            "next_episode": next_episode,
            "poster": poster_url.or_else(|| backdrop_url.clone()),
            "backdrop": backdrop_url,
            "position": entry.playback.position_seconds,
            "duration": entry.playback.duration_seconds,
            "watched": entry.playback.watched,
            "video_url": video_url,
            "file_name": file_name,
            "container": container,
            "file_size_bytes": file_size_bytes,
            "tmdb_id": files.tmdb_id,
            "subtitles": subtitles,
            "media_info": cached_media_info,
        })))
    })
}

#[derive(Deserialize)]
struct ProgressBody {
    position: f64,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    ended: bool,
}

async fn progress(
    State(app): App,
    Path(id): Path<String>,
    Json(body): Json<ProgressBody>,
) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        if !body.position.is_finite() || body.position < 0.0 {
            return Err(StatusCode::BAD_REQUEST);
        }
        let duration = body.duration.filter(|d| d.is_finite() && *d > 0.0);
        let db = app.database();
        let is_ep = is_episode(&db, &id)?;
        let ended = body.ended || duration.is_some_and(|d| body.position >= d);
        if is_ep && ended {
            db.execute(
                "INSERT INTO playback(profile,movie,position,duration,watched,last_played,session)
                 VALUES(?1,?2,0,?3,1,cast(unixepoch('subsec') * 1000 AS INTEGER),'')
                 ON CONFLICT(profile,movie) DO UPDATE SET position=0,duration=coalesce(excluded.duration,playback.duration),watched=1,last_played=excluded.last_played,session=''",
                params![app.profile, id, duration],
            )
            .map_err(internal)?;
            let next_id = series::next(&db, &id)?;
            return Ok(Json(
                json!({ "ok": true, "watched": true, "next_episode_id": next_id }),
            ));
        }
        let exists: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM movies WHERE id=?1 UNION ALL SELECT 1 FROM personal WHERE id=?1 AND kind='clip')",
                [&id],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if !exists {
            return Err(StatusCode::NOT_FOUND);
        }
        db.execute(
            "INSERT INTO playback(profile,movie,session) VALUES(?1,?2,'webui')
             ON CONFLICT(profile,movie) DO UPDATE SET session='webui'",
            params![app.profile, id],
        )
        .map_err(internal)?;
        let clamped = duration.map_or(body.position, |d| body.position.min(d));
        catalog::save_playback(&db, &app.profile, &id, "webui", clamped, duration, ended)
            .map_err(internal)?;
        Ok(Json(
            json!({ "ok": true, "watched": ended, "position": clamped }),
        ))
    })
}

#[derive(Deserialize)]
struct WatchedBody {
    watched: bool,
    #[serde(default)]
    season: Option<u32>,
}

async fn watched(
    State(app): App,
    Path((kind, id)): Path<(String, String)>,
    Json(body): Json<WatchedBody>,
) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        if !matches!(kind.as_str(), "video" | "show") || (kind == "video" && body.season.is_some())
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        let db = app.database();
        let changed = db
            .execute(
                "INSERT INTO playback(profile,movie,position,watched,session)
                 SELECT ?1,id,0,?2,'' FROM movies
                 WHERE (?3='video' AND id=?4) OR
                       (?3='show' AND json_extract(metadata,'$.series.show_id')=?4
                        AND (?5 IS NULL OR json_extract(metadata,'$.series.season')=?5))
                 ON CONFLICT(profile,movie) DO UPDATE SET position=0,watched=excluded.watched,session=''",
                params![app.profile, body.watched, kind, id, body.season],
            )
            .map_err(internal)?;
        if changed == 0 {
            return Err(StatusCode::NOT_FOUND);
        }
        Ok(Json(json!({ "ok": true, "watched": body.watched })))
    })
}

async fn fetch_subtitles(State(app): App, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let outcome = subtitles_fetch::fetch_core(&app, &id)?;
        let files = movie_files(&app, &id)?;
        let subtitles = build_subtitles_list(&app, &files, &id);
        let (status, message, fetched) = match outcome {
            subtitles_fetch::FetchOutcome::NoProviders => (
                "no_providers",
                "Add an OpenSubtitles or Subdl API key in Settings to fetch subtitles.".to_owned(),
                vec![],
            ),
            subtitles_fetch::FetchOutcome::AlreadyComplete => (
                "already_complete",
                "Danish, Vietnamese, and English subtitles are already available.".to_owned(),
                vec![],
            ),
            subtitles_fetch::FetchOutcome::Saved(list) => {
                let labels: Vec<&str> = list.iter().map(|(_, l)| l.as_str()).collect();
                let msg = format!("Fetched subtitles: {}", labels.join(", "));
                ("saved", msg, list)
            }
            subtitles_fetch::FetchOutcome::NoneFound => (
                "none_found",
                "No Danish, Vietnamese, or English subtitles were found for this title.".to_owned(),
                vec![],
            ),
        };
        Ok(Json(json!({
            "status": status,
            "message": message,
            "fetched": fetched,
            "subtitles": subtitles,
        })))
    })
}

fn tmdb_fetch_response(outcome: crate::importer::tmdb::TmdbFetchOutcome) -> Value {
    use crate::importer::tmdb::TmdbFetchOutcome;
    match outcome {
        TmdbFetchOutcome::NoApiKey => json!({
            "status": "no_key",
            "message": "Add a TMDB API key in Settings to fetch info and posters.",
            "tmdb_id": null,
        }),
        TmdbFetchOutcome::NotFound => json!({
            "status": "not_found",
            "message": "No matching entry was found on TMDB.",
            "tmdb_id": null,
        }),
        TmdbFetchOutcome::Error(err) => json!({
            "status": "error",
            "message": format!("TMDB request failed: {err}"),
            "tmdb_id": null,
        }),
        TmdbFetchOutcome::Saved { tmdb_id, title } => json!({
            "status": "saved",
            "message": format!("Fetched TMDB info for {title}."),
            "tmdb_id": tmdb_id,
        }),
    }
}

#[derive(Default, Deserialize)]
struct FetchTmdbBody {
    #[serde(default)]
    tmdb_id: Option<u64>,
}

#[derive(Deserialize)]
struct TmdbSearchQuery {
    kind: String,
    #[serde(default)]
    q: String,
    #[serde(default)]
    year: Option<u16>,
}

#[derive(Deserialize)]
struct TmdbThumbQuery {
    path: String,
}

async fn tmdb_search(
    State(app): App,
    Query(query): Query<TmdbSearchQuery>,
) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        Ok(Json(crate::importer::tmdb::search_candidates(
            &app,
            &query.kind,
            &query.q,
            query.year,
        )?))
    })
}

async fn tmdb_thumb(
    State(app): App,
    Query(query): Query<TmdbThumbQuery>,
    req: Request,
) -> ApiResult<Response> {
    if !crate::importer::tmdb::valid_image_path(&query.path) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let cache = crate::importer::tmdb::cache_file(
        &app.artwork,
        crate::importer::tmdb::ImageKind::Poster,
        &query.path,
    );
    let tmdb_path = query.path;
    static TMDB_THUMBS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(6);
    crate::personal::cached_jpeg(
        cache,
        &TMDB_THUMBS,
        move |temp| {
            crate::importer::tmdb::fetch_image(
                &tmdb_path,
                crate::importer::tmdb::ImageKind::Poster,
                temp,
            )
        },
        req,
    )
    .await
}

async fn fetch_tmdb_movie(
    State(app): App,
    Path(id): Path<String>,
    body: Option<Json<FetchTmdbBody>>,
) -> ApiResult<Json<Value>> {
    let tmdb_id = body.and_then(|Json(b)| b.tmdb_id);
    tokio::task::block_in_place(|| {
        let outcome = crate::importer::tmdb::fetch_movie_now(&app, &id, tmdb_id)?;
        Ok(Json(tmdb_fetch_response(outcome)))
    })
}

async fn fetch_tmdb_show(
    State(app): App,
    Path(id): Path<String>,
    body: Option<Json<FetchTmdbBody>>,
) -> ApiResult<Json<Value>> {
    let tmdb_id = body.and_then(|Json(b)| b.tmdb_id);
    tokio::task::block_in_place(|| {
        let outcome = crate::importer::tmdb::fetch_show_now(&app, &id, tmdb_id)?;
        Ok(Json(tmdb_fetch_response(outcome)))
    })
}

#[derive(Deserialize)]
struct AskTurnBody {
    question: String,
    answer: String,
}

#[derive(Deserialize)]
struct AskBody {
    question: String,
    #[serde(default)]
    history: Vec<AskTurnBody>,
}

async fn ask(State(app): App, Json(body): Json<AskBody>) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let question = body.question.trim();
        if question.is_empty() || question.chars().count() > 300 {
            return Err(StatusCode::BAD_REQUEST);
        }
        let history: Vec<assistant::Turn> = body
            .history
            .into_iter()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|t| assistant::Turn {
                question: t.question,
                answer: t.answer,
            })
            .collect();
        let db = app.database();
        let ai_client = assistant::client(&db).map_err(internal)?;
        drop(db);

        let (reply, movie_ids) = if let Some(client) = ai_client {
            match client.answer(&app.db_path, &app.profile, &history, question) {
                Ok(ans) => (ans.text, ans.movies),
                Err(err) => {
                    eprintln!("WebUI Ask AI: {err:#}");
                    local_search_answer(&app, question, LocalReason::AiFailed(format!("{err:#}")))?
                }
            }
        } else {
            local_search_answer(&app, question, LocalReason::NoAi)?
        };

        let mut movies = Vec::new();
        if !movie_ids.is_empty() {
            let db = app.database();
            let mut art_stmt = db
                .prepare(
                    "SELECT coalesce(assets->>'poster', CASE WHEN assets->>'tmdb_poster' IS NOT NULL THEN 'primary.jpg' END),
                            coalesce(assets->>'backdrop', CASE WHEN assets->>'tmdb_backdrop' IS NOT NULL THEN 'backdrop.jpg' END)
                     FROM film_assets WHERE id=?1",
                )
                .map_err(internal)?;
            let mut posters_map: HashMap<String, (Option<PathBuf>, Option<PathBuf>)> =
                HashMap::new();
            for mid in &movie_ids {
                if let Some(files) = app.library.movies.get(mid) {
                    posters_map.insert(mid.clone(), (files.poster.clone(), files.backdrop.clone()));
                } else if let Ok((p, b)) = art_stmt.query_row([mid], |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?.map(PathBuf::from),
                        r.get::<_, Option<String>>(1)?.map(PathBuf::from),
                    ))
                }) {
                    posters_map.insert(mid.clone(), (p, b));
                }
            }
            for mid in &movie_ids {
                if let Some(entry) = catalog::entries(&db, &app.profile, Some(mid))
                    .map_err(internal)?
                    .pop()
                {
                    let (p, b) = posters_map.get(mid).cloned().unwrap_or((None, None));
                    let backdrop = b
                        .as_deref()
                        .map(|path| asset_url(&app, "backdrop", mid, path));
                    let poster = p
                        .as_deref()
                        .map(|path| asset_url(&app, "poster", mid, path))
                        .or_else(|| backdrop.clone());
                    let han_viet_title = crate::hanviet::for_title(
                        entry.movie.original_title.as_deref(),
                        entry.movie.original_language.as_deref(),
                    );
                    let romanized_title = crate::romanize::for_title(
                        entry.movie.original_title.as_deref(),
                        entry.movie.original_language.as_deref(),
                    );
                    movies.push(json!({
                        "id": entry.movie.id,
                        "title": entry.movie.title,
                        "original_title": entry.movie.original_title,
                        "original_language": entry.movie.original_language,
                        "han_viet_title": han_viet_title,
                        "romanized_title": romanized_title,
                        "year": entry.movie.year,
                        "overview": entry.movie.overview,
                        "poster": poster,
                        "backdrop": backdrop,
                    }));
                }
            }
        }
        Ok(Json(json!({ "reply": reply, "movies": movies })))
    })
}

enum LocalReason {
    NoAi,
    AiFailed(String),
}

/// Answers a question without AI. The filter understands title words, a genre,
/// "unwatched" and a maximum runtime such as "under 1h30min".
fn local_search_answer(
    app: &Pilot,
    question: &str,
    reason: LocalReason,
) -> ApiResult<(String, Vec<String>)> {
    let filters = crate::ask::Filters::from_speech(question);
    let entries = catalog::entries(&app.database(), &app.profile, None).map_err(internal)?;
    let ids: Vec<String> = entries
        .into_iter()
        .filter(|entry| filters.matches(entry))
        .map(|entry| entry.movie.id)
        .take(12)
        .collect();
    let mut reply = if ids.is_empty() {
        "No movies in your library matched.".to_owned()
    } else if ids.len() == 1 {
        "Found 1 matching movie in your library.".to_owned()
    } else {
        format!("Found {} matching movies in your library.", ids.len())
    };
    match reason {
        LocalReason::AiFailed(error) => reply.push_str(&format!(
            " The AI provider failed ({error}), so MediaCave used local search. Check the key, model and balance in Library settings → Ask MediaCave."
        )),
        LocalReason::NoAi if ids.is_empty() => reply.push_str(
            " Local search understands titles, actors, genres, \"unwatched\" and lengths like \"under 1h30min\". For other questions, add an AI provider in Library settings → Ask MediaCave.",
        ),
        LocalReason::NoAi => {}
    }
    Ok((reply, ids))
}

async fn photos(State(app): App) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let mut items: Vec<Value> = app
            .library
            .albums
            .iter()
            .map(|(id, album)| {
                json!({
                    "kind": "album",
                    "id": id,
                    "title": album.title,
                    "count": album.photos.len(),
                    "thumb": format!("{}/media/thumbnail/{id}/0.jpg", app.base),
                })
            })
            .collect();
        if app.personal.contains_key("photo") {
            let db = app.database();
            let thumbs = personal::folder_preview_urls(&app, &db, "photo", 4).map_err(internal)?;
            items.insert(
                0,
                json!({
                    "kind": "folder",
                    "id": "photo",
                    "title": personal::root_title("photo"),
                    "thumb": thumbs.first(),
                    "thumbs": thumbs,
                }),
            );
        }
        Ok(Json(json!({ "items": items })))
    })
}

async fn home_videos(State(app): App) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let db = app.database();
        let mut items = Vec::new();
        for id in ["home", "misc"] {
            if !app.personal.contains_key(id) {
                continue;
            }
            let thumbs = personal::folder_preview_urls(&app, &db, id, 4).map_err(internal)?;
            items.push(json!({
                "kind": "folder",
                "id": id,
                "title": personal::root_title(id),
                "thumb": thumbs.first(),
                "thumbs": thumbs,
            }));
        }
        Ok(Json(json!({ "items": items })))
    })
}

#[derive(Default, Deserialize)]
struct FolderQuery {
    #[serde(default)]
    offset: u32,
}

async fn folder(
    State(app): App,
    Path(id): Path<String>,
    Query(q): Query<FolderQuery>,
) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let (_, title) = personal::folder_info(&app, &id)?;
        let db = app.database();
        let raw_rows: Vec<_> = {
            let mut stmt = db
                .prepare(
                    "SELECT i.id,i.title,i.kind,coalesce(p.position,0),coalesce(p.watched,0),p.duration,i.path
                     FROM personal i LEFT JOIN playback p ON p.movie=i.id AND p.profile=?1 WHERE parent=?2
                     ORDER BY i.kind='folder' DESC, i.title COLLATE NOCASE, i.id LIMIT 121 OFFSET ?3",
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
                        r.get::<_, String>(6)?,
                    ))
                })
                .map_err(internal)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(internal)?
        };
        let mut items = Vec::new();
        let mut has_more = false;
        for (idx, (key, name, kind, position, watched, duration, path)) in
            raw_rows.into_iter().enumerate()
        {
            if idx == 120 {
                has_more = true;
                break;
            }
            let (thumb, thumbs) = if kind == "folder" {
                let list = personal::folder_preview_urls(&app, &db, &key, 4).map_err(internal)?;
                (list.first().cloned(), Some(list))
            } else {
                (
                    Some(format!("{}/media/album-preview/{key}/thumb.jpg", app.base)),
                    None,
                )
            };
            items.push(json!({
                "id": key,
                "title": name,
                "kind": kind,
                "thumb": thumb,
                "thumbs": thumbs,
                "view": if kind == "image" { Some(format!("{}/media/album-preview/{key}/view.jpg", app.base)) } else { None },
                "video_url": (kind == "clip").then(|| asset_url(&app, "movie", &key, std::path::Path::new(&path))),
                "position": position,
                "watched": watched,
                "duration": duration,
            }));
        }
        Ok(Json(json!({
            "id": id,
            "title": title,
            "has_more": has_more,
            "next_offset": q.offset + 120,
            "items": items,
        })))
    })
}

async fn album(State(app): App, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let album = app.library.albums.get(&id).ok_or(StatusCode::NOT_FOUND)?;
    let items: Vec<Value> = album
        .photos
        .iter()
        .enumerate()
        .map(|(index, photo)| {
            json!({
                "title": photo.title,
                "thumb": format!("{}/media/thumbnail/{id}/{index}.jpg", app.base),
                "image": asset_url(&app, "photo", &format!("{id}/{index}"), &photo.image),
            })
        })
        .collect();
    Ok(Json(json!({
        "id": id,
        "title": album.title,
        "items": items,
    })))
}
