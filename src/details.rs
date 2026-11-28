use axum::{
    Json,
    extract::{Path as RoutePath, Query, Request, State},
    http::StatusCode,
    response::Response,
};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{LazyLock, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

type CachedBadge = (u64, i128, usize, String);
static PROBES: Semaphore = Semaphore::const_new(2);
static BADGE_CACHE: LazyLock<Mutex<HashMap<PathBuf, CachedBadge>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

use crate::{
    catalog::{self, Movie},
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

pub(crate) async fn video(
    State(app): App,
    RoutePath(id): RoutePath<String>,
    Query(query): Query<PlayerQuery>,
) -> ApiResult<Json<Value>> {
    let files = tokio::task::block_in_place(|| movie_files(&app, &id))?;
    let video = files.video.clone();
    let sub_count = files.subtitles.len();
    let video_stat = tokio::task::block_in_place(|| {
        video.metadata().ok().map(|m| {
            (
                m.len(),
                i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec()),
            )
        })
    });
    let cached_badges = video_stat.and_then(|(len, mtime)| {
        let cache = BADGE_CACHE.lock().ok()?;
        let (c_len, c_mtime, c_subs, badges) = cache.get(&video)?;
        (*c_len == len && *c_mtime == mtime && *c_subs == sub_count).then(|| badges.clone())
    });
    let badges = if let Some(badges) = cached_badges {
        badges
    } else {
        let probe_path = video.clone();
        let streams = if let Ok(permit) = PROBES.try_acquire() {
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                probe(&probe_path, Duration::from_secs(2))
            })
            .await
            .map_err(internal)?
            .ok()
        } else {
            None
        };
        let computed = media_badges(streams.as_ref(), sub_count);
        if streams.is_some()
            && let Some((len, mtime)) = video_stat
            && let Ok(mut cache) = BADGE_CACHE.lock()
        {
            if cache.len() >= 512 {
                cache.clear();
            }
            cache.insert(video, (len, mtime, sub_count, computed.clone()));
        }
        computed
    };
    tokio::task::block_in_place(|| {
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
            for (i, button) in buttons.iter_mut().enumerate() {
                button["layout"] = json!(format!("{},5,3,1", i * 3));
            }
        }
        let image = files
            .poster
            .map(|path| asset_url(&app, "poster", &id, &path));
        let background = files
            .backdrop
            .map(|path| asset_url(&app, "backdrop", &id, &path))
            .or_else(|| image.clone());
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
        Ok(Json(overview(
            &info,
            image.clone(),
            image,
            "",
            vec![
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
            ],
        )))
    })
}

pub(crate) async fn show_poster(
    State(app): App,
    RoutePath(id): RoutePath<String>,
    req: Request,
) -> ApiResult<Response> {
    let (relative, path) = tokio::task::block_in_place(|| -> ApiResult<_> {
        let relative: String = app
            .database()
            .query_row(
                "SELECT poster FROM shows WHERE id=?1 AND poster IS NOT NULL",
                [id],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?
            .ok_or(StatusCode::NOT_FOUND)?;
        let path = crate::importer::resolve(
            app.series.as_ref().ok_or(StatusCode::NOT_FOUND)?,
            std::path::Path::new(&relative),
        )?;
        Ok((relative, path))
    })?;
    serve_asset(&relative, &path, req).await
}

fn probe(path: &Path, limit: Duration) -> anyhow::Result<Value> {
    crate::media_command::probe_with_limit(Command::new("ffprobe").args(["-v","error","-probesize","500000","-analyzeduration","500000","-show_entries",
        "format=format_name,duration,size:stream=codec_type,codec_name,width,height,channels,channel_layout,color_transfer:stream_tags=language,title:stream_disposition=default,forced,hearing_impaired,attached_pic",
        "-of","json"]).arg(path).stdin(std::process::Stdio::null()),limit)
}

fn codec_label(codec: &str) -> String {
    match codec {
        "ac3" => "Dolby Digital".into(),
        "eac3" => "Dolby Digital Plus".into(),
        "truehd" => "Dolby TrueHD".into(),
        "subrip" => "SubRip".into(),
        "h264" => "H.264".into(),
        _ => codec.to_ascii_uppercase(),
    }
}

fn media_badges(info: Option<&Value>, prepared_subtitles: usize) -> String {
    let streams = info
        .and_then(|data| data["streams"].as_array())
        .into_iter()
        .flatten();
    let mut video = Vec::new();
    let mut audio = BTreeSet::new();
    let mut embedded_subtitles = 0;
    for stream in streams {
        let codec = stream["codec_name"].as_str();
        match stream["codec_type"].as_str() {
            Some("video") if stream["disposition"]["attached_pic"] != 1 && video.is_empty() => {
                if let (Some(w), Some(h)) = (stream["width"].as_u64(), stream["height"].as_u64()) {
                    let resolution = if w >= 7500 || h >= 4000 {
                        "8K".into()
                    } else if w >= 3800 || h >= 2100 {
                        "4K".into()
                    } else if w >= 1850 || h >= 1050 {
                        "1080p".into()
                    } else if w >= 1200 || h >= 700 {
                        "720p".into()
                    } else {
                        format!("{w} × {h}")
                    };
                    video.push(resolution);
                }
                video.extend(codec.map(codec_label));
                match stream["color_transfer"].as_str() {
                    Some("smpte2084") => video.push("HDR (PQ)".into()),
                    Some("arib-std-b67") => video.push("HDR (HLG)".into()),
                    _ => {}
                }
            }
            Some("audio") => {
                if let Some(codec) = codec {
                    audio.insert(codec_label(codec));
                }
            }
            Some("subtitle") => embedded_subtitles += 1,
            _ => {}
        }
    }
    let mut badges = Vec::new();
    if !video.is_empty() {
        badges.push(format!(
            "{{ico:msx-white:high-quality}} {}",
            video.join(" · ")
        ));
    }
    if !audio.is_empty() {
        badges.push(format!(
            "{{ico:msx-white:volume-up}} {}",
            audio.into_iter().collect::<Vec<_>>().join(" / ")
        ));
    }
    if prepared_subtitles > 0 || embedded_subtitles > 0 {
        badges.push("{ico:msx-white:subtitles} Subtitles".into());
    }
    badges.join("   ")
}

fn language(code: &str) -> &str {
    match code {
        "eng" | "en" => "English",
        "dan" | "da" => "Danish",
        "vie" | "vi" => "Vietnamese",
        "und" | "" => "Unspecified language",
        _ => code,
    }
}

fn stream_text(s: &Value) -> Option<(&'static str, String)> {
    let codec = s["codec_name"].as_str().unwrap_or("unknown");
    let mut parts = vec![codec_label(codec)];
    let kind = match s["codec_type"].as_str()? {
        "video" if s["disposition"]["attached_pic"] != 1 => {
            if let (Some(w), Some(h)) = (s["width"].as_u64(), s["height"].as_u64()) {
                parts.push(format!("{w} × {h}"));
            }
            match s["color_transfer"].as_str() {
                Some("smpte2084") => parts.push("HDR (PQ)".into()),
                Some("arib-std-b67") => parts.push("HDR (HLG)".into()),
                _ => {}
            }
            "Video"
        }
        kind @ ("audio" | "subtitle") => {
            parts.push(language(s["tags"]["language"].as_str().unwrap_or("")).to_owned());
            if let Some(layout) = s["channel_layout"].as_str() {
                parts.push(layout.into());
            } else if let Some(channels) = s["channels"].as_u64() {
                parts.push(format!("{channels} channels"));
            }
            if let Some(name) = s["tags"]["title"].as_str().filter(|name| !name.is_empty()) {
                parts.push(escape_msx(name));
            }
            for (flag, label) in [
                ("default", "default"),
                ("forced", "forced"),
                ("hearing_impaired", "SDH"),
            ] {
                if s["disposition"][flag] == 1 {
                    parts.push(label.into());
                }
            }
            if kind == "audio" { "Audio" } else { "Subtitle" }
        }
        _ => return None,
    };
    Some((kind, parts.join(" · ")))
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
    let permit = PROBES.acquire().await.map_err(internal)?;
    let video = files.video.clone();
    let info = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        probe(&video, crate::media_command::PROBE)
    })
    .await
    .map_err(internal)?;
    let mut rows = vec![("File", escape_msx(&name))];
    if let Ok(info) = info {
        if let Some(format) = info["format"]["format_name"].as_str() {
            let container = match format {
                "matroska,webm" => "Matroska / WebM",
                "mov,mp4,m4a,3gp,3g2,mj2" => "MP4 / QuickTime",
                name => name,
            };
            let size = info["format"]["size"]
                .as_str()
                .and_then(|s| s.parse::<u64>().ok())
                .map(|bytes| format!(" · {:.2} GiB", bytes as f64 / 1_073_741_824.0))
                .unwrap_or_default();
            rows.push(("Container", format!("{container}{size}")));
        }
        if let Some(seconds) = info["format"]["duration"]
            .as_str()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|s| s.is_finite() && *s >= 0.0)
        {
            let n = seconds as u64;
            rows.push((
                "Duration",
                format!("{}:{:02}:{:02}", n / 3600, (n / 60) % 60, n % 60),
            ));
        }
        if let Some(streams) = info["streams"].as_array() {
            rows.extend(streams.iter().filter_map(stream_text));
        }
    } else {
        rows.push((
            "Tracks",
            "MediaCave could not read the stream information.".into(),
        ));
    }
    for track in files.subtitles.values() {
        rows.push(("Prepared text subtitle", escape_msx(&track.label)));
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
            year: Some(2024),
            runtime_minutes: Some(90),
            overview: Some("Line 1 {ico:bad}\nLine 2".into()),
            director: Some("Dir {X}".into()),
            genres: vec!["Drama {1}".into()],
            cast: vec!["Actor {A}".into()],
        };
        let page = overview(
            &movie,
            None,
            Some("http://example.test/bg.jpg".into()),
            "{ico:msx-white:high-quality} 4K",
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
        assert!(text.contains("{ico:msx-white:high-quality} 4K"));
        assert!(text.contains("Drama (1)"));
        assert!(text.contains("Line 1 (ico:bad){br}Line 2"));
        assert!(text.contains("Director ·{col} Dir (X)"));
        assert!(text.contains("Cast ·{col} Actor (A)"));
    }
}
