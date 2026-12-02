use axum::{
    Json,
    extract::{Path as RoutePath, Query, Request, State},
    http::StatusCode,
    response::Response,
};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::path::Path;
use tokio::sync::Semaphore;

use crate::{
    catalog::{self, Movie},
    importer::tmdb::{self, ImageKind},
    tv::{
        ApiResult, App, PLEX_CTA, PLEX_GOLD, PLEX_MUTED, PLEX_PANEL, PLEX_SURFACE, PlayerQuery,
        asset_url, internal, movie_files, playback_footer, serve_asset,
    },
};

fn button(label: &str, action: String, layout: &str, icon: &str, primary: bool) -> Value {
    json!({
        "type": "button",
        "label": label,
        "action": action,
        "layout": layout,
        "icon": icon,
        "round": true,
        "color": if primary { PLEX_CTA } else { PLEX_PANEL },
    })
}

pub(crate) fn watched_action(base: &str, path: &str, watched: bool, season: Option<u32>) -> String {
    let query = season.map(|n| format!("?season={n}")).unwrap_or_default();
    format!("execute:{base}/msx/watched/{path}/{}{query}", !watched)
}

pub(crate) fn watched_label(watched: bool) -> &'static str {
    if watched {
        "Mark unwatched"
    } else {
        "Mark watched"
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct WatchedQuery {
    season: Option<u32>,
}

pub(crate) async fn set_watched(
    State(app): App,
    RoutePath((kind, id, value)): RoutePath<(String, String, bool)>,
    Query(query): Query<WatchedQuery>,
) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        if !matches!(kind.as_str(), "video" | "show") || (kind == "video" && query.season.is_some())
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
                rusqlite::params![app.profile, value, kind, id, query.season],
            )
            .map_err(internal)?;
        if changed == 0 {
            return Err(StatusCode::NOT_FOUND);
        }
        Ok(crate::tv::msx_action(json!({"action":"reload:content"})))
    })
}

fn escape_msx(text: &str) -> String {
    text.replace('{', "(").replace('}', ")")
}

fn escape_msx_multiline(text: &str) -> String {
    escape_msx(text)
        .replace("\r\n", "{br}")
        .replace(['\r', '\n'], "{br}")
}

fn overview(
    movie: &Movie,
    poster: Option<String>,
    background: Option<String>,
    badges: &str,
    buttons: Vec<Value>,
) -> Value {
    let mut lines = Vec::new();
    if let Some(year) = movie.year {
        lines.push(format!("{{col:{PLEX_GOLD}}}{year}{{col}}"));
    }
    if let Some(runtime) = movie.runtime_minutes {
        lines.push(format!("{{col:{PLEX_MUTED}}}{runtime} min{{col}}"));
    }
    lines.extend(
        movie
            .genres
            .iter()
            .map(|genre| format!("{{col:{PLEX_MUTED}}}{}{{col}}", escape_msx(genre))),
    );
    let mut text = Vec::new();
    let orig = movie
        .original_title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case(movie.title.trim()));
    let hv = crate::hanviet::for_title(
        movie.original_title.as_deref(),
        movie.original_language.as_deref(),
    )
    .or_else(|| {
        crate::romanize::for_title(
            movie.original_title.as_deref(),
            movie.original_language.as_deref(),
        )
    });
    if orig.is_some() || hv.is_some() {
        let mut parts = Vec::new();
        if let Some(o) = orig {
            parts.push(escape_msx(o));
        }
        if let Some(h) = hv {
            parts.push(format!("{{col:{PLEX_GOLD}}}{}{{col}}", escape_msx(&h)));
        }
        text.push(format!("{{col:{PLEX_MUTED}}}{}{{col}}", parts.join(" · ")));
    }
    if !lines.is_empty() {
        text.push(lines.join(" · "));
    }
    if !badges.is_empty() {
        text.push(badges.to_owned());
    }
    if let Some(plot) = &movie.overview {
        text.push(escape_msx_multiline(plot));
    }
    if let Some(director) = &movie.director {
        text.push(format!(
            "{{col:{PLEX_MUTED}}}Director ·{{col}} {}",
            escape_msx(director)
        ));
    }
    if !movie.cast.is_empty() {
        text.push(format!(
            "{{col:{PLEX_MUTED}}}Cast ·{{col}} {}",
            movie
                .cast
                .iter()
                .take(8)
                .map(|member| escape_msx(member))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let mut items = buttons;
    let layout = if let Some(url) = poster {
        items.push(json!({"type":"space","layout":"0,0,3,5","round":true,"color":PLEX_SURFACE,"image":url,"imageFiller":"fit"}));
        "3,0,9,5"
    } else {
        "0,0,12,5"
    };
    if !text.is_empty() {
        items.push(json!({"type":"space","color":PLEX_PANEL,"round":true,"layout":layout,"text":text.join("{br}{br}")}));
    }
    let mut root = json!({"type":"pages","headline":movie.title,"pages":[{"items":items}]});
    if let Some(bg) = background {
        root["background"] = json!(bg);
    }
    root
}

fn assign_button_layouts(buttons: &mut [Value]) {
    let layouts: &[&str] = match buttons.len() {
        1 => &["0,5,12,1"],
        2 => &["0,5,6,1", "6,5,6,1"],
        3 => &["0,5,4,1", "4,5,4,1", "8,5,4,1"],
        4 => &["0,5,3,1", "3,5,3,1", "6,5,3,1", "9,5,3,1"],
        5 => &["0,5,3,1", "3,5,2,1", "5,5,2,1", "7,5,2,1", "9,5,3,1"],
        _ => &[
            "0,5,2,1", "2,5,2,1", "4,5,2,1", "6,5,2,1", "8,5,2,1", "10,5,2,1",
        ],
    };
    for (button, layout) in buttons.iter_mut().zip(layouts) {
        button["layout"] = json!(layout);
    }
}

pub(crate) async fn video(
    State(app): App,
    RoutePath(id): RoutePath<String>,
    Query(query): Query<PlayerQuery>,
) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let files = movie_files(&app, &id)?;
        let badges = if files.subtitles.is_empty() {
            String::new()
        } else {
            let labels: Vec<&str> = files.subtitles.values().map(|t| t.label.as_str()).collect();
            format!(
                "{{ico:msx-white:subtitles}} Subtitles ({})",
                labels.join(", ")
            )
        };
        let db = app.database();
        let entry = catalog::entries(&db, &app.profile, Some(&id))
            .map_err(internal)?
            .pop()
            .ok_or(StatusCode::NOT_FOUND)?;
        let label = if entry.playback.position_seconds >= 1.0 {
            playback_footer(entry.playback.position_seconds, false, None)
        } else {
            "Play".to_owned()
        };
        let mut play = format!(
            "execute:{}/msx/play/{id}?player={}",
            app.base,
            query.player.name()
        );
        if let Some(key) = query.subtitle.as_ref()
            && files.sidecars.contains_key(key)
        {
            play.push_str(&format!("&subtitle={key}"));
        }
        let mut primary = button(&label, play, "0,5,4,1", "play-arrow", true);
        primary["focus"] = json!(true);
        let mut buttons = vec![
            primary,
            button(
                "Media info",
                format!("content:{}/msx/media-info/{id}", app.base),
                "4,5,4,1",
                "info-outline",
                false,
            ),
            button(
                watched_label(entry.playback.watched),
                watched_action(
                    &app.base,
                    &format!("video/{id}"),
                    entry.playback.watched,
                    None,
                ),
                "8,5,4,1",
                if entry.playback.watched {
                    "visibility-off"
                } else {
                    "check-circle"
                },
                false,
            ),
        ];
        if query.shield {
            let mut launch = format!("execute:{}/msx/play/{id}?player=vlc", app.base);
            if let Some(key) = &query.subtitle
                && files.sidecars.contains_key(key)
            {
                launch.push_str(&format!("&subtitle={key}"));
            }
            buttons.push(button(
                "Play in VLC",
                launch,
                "9,5,3,1",
                "smart-display",
                false,
            ));
        }
        if !files.series && files.subtitles.is_empty() {
            buttons.push(button(
                "Fetch subtitles",
                format!("execute:{}/msx/fetch-subtitles/{id}", app.base),
                "9,5,3,1",
                "subtitles",
                false,
            ));
        }
        if !files.series
            && !app.library.movies.contains_key(&id)
            && (files.tmdb_id.is_none() || files.poster.is_none())
        {
            buttons.push(button(
                "Fetch TMDB info",
                format!("execute:{}/msx/fetch-tmdb/{id}", app.base),
                "9,5,3,1",
                "image",
                false,
            ));
        }
        assign_button_layouts(&mut buttons);
        let poster_url = files
            .poster
            .as_ref()
            .map(|path| asset_url(&app, "poster", &id, path));
        let backdrop_url = files
            .backdrop
            .as_ref()
            .map(|path| asset_url(&app, "backdrop", &id, path));
        let image = poster_url.or_else(|| backdrop_url.clone());
        let background = backdrop_url.or_else(|| image.clone());
        Ok(Json(overview(
            &entry.movie,
            image,
            background,
            &badges,
            buttons,
        )))
    })
}

pub(crate) async fn show(
    State(app): App,
    RoutePath(id): RoutePath<String>,
    Query(query): Query<PlayerQuery>,
) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let db = app.database();
        let (data, poster): (String, bool) = db
            .query_row(
                "SELECT metadata,poster IS NOT NULL FROM shows WHERE id=?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(internal)?
            .ok_or(StatusCode::NOT_FOUND)?;
        let all_watched: bool = db
            .query_row(
                "SELECT coalesce(min(coalesce(p.watched,0)),0)
        FROM movies m LEFT JOIN playback p ON p.movie=m.id AND p.profile=?1
        WHERE json_extract(metadata,'$.series.show_id')=?2",
                (&app.profile, &id),
                |r| r.get(0),
            )
            .map_err(internal)?;
        let info: Movie = serde_json::from_str(&data).map_err(internal)?;
        let image = poster.then(|| format!("{}/media/show-poster/{id}", app.base));
        let mut seasons_btn = button(
            "Seasons",
            format!(
                "content:{}/msx/show/{id}?player={}",
                app.base,
                query.navigation()
            ),
            "0,5,6,1",
            "video-library",
            true,
        );
        seasons_btn["focus"] = json!(true);
        let mut buttons = vec![
            seasons_btn,
            button(
                watched_label(all_watched),
                watched_action(&app.base, &format!("show/{id}"), all_watched, None),
                "6,5,6,1",
                if all_watched {
                    "visibility-off"
                } else {
                    "check-circle"
                },
                false,
            ),
            button(
                "Fetch TMDB info",
                format!("execute:{}/msx/show/{id}/fetch-tmdb", app.base),
                "8,5,4,1",
                "image",
                false,
            ),
        ];
        assign_button_layouts(&mut buttons);
        Ok(Json(overview(&info, image.clone(), image, "", buttons)))
    })
}

fn tmdb_msx_action(outcome: tmdb::TmdbFetchOutcome) -> Json<Value> {
    let action = match outcome {
        tmdb::TmdbFetchOutcome::NoApiKey => {
            "info:Add a TMDB API key in Settings to fetch info and posters.".to_owned()
        }
        tmdb::TmdbFetchOutcome::NotFound => "info:No matching entry was found on TMDB.".to_owned(),
        tmdb::TmdbFetchOutcome::Error(err) => format!("info:TMDB request failed: {err}"),
        tmdb::TmdbFetchOutcome::Saved { .. } => "reload:content".to_owned(),
    };
    crate::tv::msx_action(json!({ "action": action }))
}

pub(crate) async fn fetch_tmdb_movie(
    State(app): App,
    RoutePath(id): RoutePath<String>,
) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| Ok(tmdb_msx_action(tmdb::fetch_movie_now(&app, &id, None)?)))
}

pub(crate) async fn fetch_tmdb_show(
    State(app): App,
    RoutePath(id): RoutePath<String>,
) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| Ok(tmdb_msx_action(tmdb::fetch_show_now(&app, &id, None)?)))
}

pub(crate) async fn show_poster(
    State(app): App,
    RoutePath(id): RoutePath<String>,
    req: Request,
) -> ApiResult<Response> {
    enum Source {
        Local(String, std::path::PathBuf),
        Tmdb(String, std::path::PathBuf),
    }
    let source = tokio::task::block_in_place(|| -> ApiResult<Source> {
        let poster_val: String = app
            .database()
            .query_row(
                "SELECT poster FROM shows WHERE id=?1 AND poster IS NOT NULL",
                [id],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?
            .ok_or(StatusCode::NOT_FOUND)?;
        if let Some(tmdb_path) = poster_val.strip_prefix("tmdb:")
            && tmdb::valid_image_path(tmdb_path)
        {
            let cache = tmdb::cache_file(&app.artwork, ImageKind::Poster, tmdb_path);
            return Ok(Source::Tmdb(tmdb_path.to_owned(), cache));
        }
        let path = crate::importer::resolve(
            app.series.as_ref().ok_or(StatusCode::NOT_FOUND)?,
            Path::new(&poster_val),
        )?;
        Ok(Source::Local(poster_val, path))
    })?;
    match source {
        Source::Local(relative, path) => serve_asset(&relative, &path, req).await,
        Source::Tmdb(tmdb_path, cache) => {
            static SHOW_ARTWORK: Semaphore = Semaphore::const_new(6);
            crate::personal::cached_jpeg(
                cache,
                &SHOW_ARTWORK,
                move |temp| tmdb::fetch_image(&tmdb_path, ImageKind::Poster, temp),
                req,
            )
            .await
        }
    }
}

pub(crate) async fn media_info(
    State(app): App,
    RoutePath(id): RoutePath<String>,
) -> ApiResult<Json<Value>> {
    let files = tokio::task::block_in_place(|| movie_files(&app, &id))?;
    let name = files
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
    let size = tokio::fs::metadata(&files.video)
        .await
        .ok()
        .map(|m| {
            let gib = m.len() as f64 / 1_073_741_824.0;
            if gib >= 0.1 {
                format!(" · {gib:.2} GiB")
            } else {
                format!(" · {:.1} MiB", m.len() as f64 / 1_048_576.0)
            }
        })
        .unwrap_or_default();
    let mut rows = vec![
        ("File", escape_msx(&name)),
        ("Container", format!("{container}{size}")),
    ];
    if files.subtitles.is_empty() {
        rows.push(("Subtitles", "None".into()));
    } else {
        for track in files.subtitles.values() {
            rows.push(("Subtitle", escape_msx(&track.label)));
        }
    }
    if let Some(tmdb_id) = files.tmdb_id {
        rows.push(("TMDB", format!("#{tmdb_id}")));
    }
    let items = rows
        .into_iter()
        .map(|(heading, text)| json!({"title":format!("{{col:{PLEX_MUTED}}}{heading} ·{{col}} {text}")}))
        .collect::<Vec<_>>();
    let mut root = json!({
        "type":"pages",
        "headline":"Media info",
        "template":{"type":"default","layout":"0,0,12,1","centration":"title","color":PLEX_PANEL,"round":true},
        "items":items
    });
    let background = files
        .backdrop
        .map(|path| asset_url(&app, "backdrop", &id, &path))
        .or_else(|| {
            files
                .poster
                .map(|path| asset_url(&app, "poster", &id, &path))
        });
    if let Some(bg) = background {
        root["background"] = json!(bg);
    }
    Ok(Json(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overview_escapes_msx_braces_and_newlines_while_keeping_badges() {
        let movie = Movie {
            id: "test".into(),
            title: "Test".into(),
            original_title: None,
            original_language: None,
            year: Some(2024),
            runtime_minutes: Some(90),
            overview: Some("Line 1 {ico:bad}\nLine 2".into()),
            director: Some("Dir {X}".into()),
            genres: vec!["Drama {1}".into()],
            cast: vec!["Actor {A}".into()],
            cast_photos: Default::default(),
        };
        let page = overview(
            &movie,
            None,
            Some("http://example.test/bg.jpg".into()),
            "{ico:msx-white:subtitles} Subtitles (English)",
            vec![button(
                "Play",
                "execute:play".into(),
                "0,5,4,1",
                "play-arrow",
                true,
            )],
        );
        assert_eq!(page["background"], "http://example.test/bg.jpg");
        assert_eq!(page["pages"][0]["items"][0]["color"], PLEX_CTA);
        assert_eq!(page["pages"][0]["items"][0]["round"], true);
        let text = page["pages"][0]["items"][1]["text"].as_str().unwrap();
        assert!(text.contains("{ico:msx-white:subtitles} Subtitles (English)"));
        assert!(text.contains("Drama (1)"));
        assert!(text.contains("Line 1 (ico:bad){br}Line 2"));
        assert!(text.contains("Director ·{col} Dir (X)"));
        assert!(text.contains("Cast ·{col} Actor (A)"));
    }
}
