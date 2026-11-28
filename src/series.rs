use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use crate::{
    settings::Grid,
    tv::{
        ApiResult, App, PLEX_PANEL, PlayerQuery, apply_plex_progress, grid_page, internal,
        playback_footer,
    },
};

struct Episode {
    id: String,
    show_id: String,
    show: String,
    season: u32,
    number: u32,
    title: String,
    position: f64,
    duration: Option<f64>,
    watched: bool,
    sidecars: String,
    has_show_poster: bool,
}

fn episodes(db: &Connection, profile: &str, show_id: Option<&str>) -> ApiResult<Vec<Episode>> {
    let mut stmt = db.prepare(
        "SELECT m.id, json_extract(m.metadata,'$.series.show_id'), json_extract(m.metadata,'$.series.show'),
                json_extract(m.metadata,'$.series.season'), json_extract(m.metadata,'$.series.episode'),
                json_extract(m.metadata,'$.title'), coalesce(p.position,0), coalesce(p.watched,0),
                coalesce(json_extract(f.assets,'$.sidecars'),'{}'), p.duration, s.poster IS NOT NULL
         FROM movies m
         JOIN film_assets f USING(id)
         LEFT JOIN playback p ON p.movie=m.id AND p.profile=?1
         LEFT JOIN shows s ON s.id=json_extract(m.metadata,'$.series.show_id')
         WHERE json_extract(m.metadata,'$.series') IS NOT NULL
           AND (?2 IS NULL OR json_extract(m.metadata,'$.series.show_id')=?2)
         ORDER BY 3 COLLATE NOCASE, 4, 5, m.id"
    ).map_err(internal)?;
    stmt.query_map((profile, show_id), |r| {
        Ok(Episode {
            id: r.get(0)?,
            show_id: r.get(1)?,
            show: r.get(2)?,
            season: r.get(3)?,
            number: r.get(4)?,
            title: r.get(5)?,
            position: r.get(6)?,
            watched: r.get(7)?,
            sidecars: r.get(8)?,
            duration: r.get(9)?,
            has_show_poster: r.get(10)?,
        })
    })
    .map_err(internal)?
    .collect::<rusqlite::Result<_>>()
    .map_err(internal)
}

pub(crate) async fn shows(
    State(app): App,
    Query(query): Query<PlayerQuery>,
) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let db = app.database();
        struct ShowRow {
            id: String,
            title: String,
            has_poster: bool,
            total: usize,
            watched: usize,
        }
        let mut shows = BTreeMap::<(String, String), ShowRow>::new();
        for e in episodes(&db, &app.profile, None)? {
            let entry = shows
                .entry((e.show.to_lowercase(), e.show_id.clone()))
                .or_insert(ShowRow {
                    id: e.show_id,
                    title: e.show,
                    has_poster: e.has_show_poster,
                    total: 0,
                    watched: 0,
                });
            entry.total += 1;
            if e.watched {
                entry.watched += 1;
            }
        }
        let mut background = None;
        let items = shows
            .into_values()
            .map(|show| {
                let all_watched = show.total > 0 && show.watched == show.total;
                let mut item = json!({
                    "title": show.title,
                    "titleFooter": if all_watched { "Watched".into() } else { format!("{} episodes", show.total) },
                    "action": format!("content:{}/msx/show/{}/details?player={}", app.base, show.id, query.navigation())
                });
                if show.has_poster {
                    let poster = format!("{}/media/show-poster/{}", app.base, show.id);
                    if background.is_none() {
                        background = Some(poster.clone());
                    }
                    item["image"] = json!(poster);
                } else {
                    item["icon"] = json!("live-tv");
                }
                apply_plex_progress(&mut item, 0.0, None, all_watched);
                item
            })
            .collect();
        let mut page = grid_page(
            "TV Shows",
            items,
            Grid::Shows.per_page(&db).map_err(internal)?,
        );
        page["template"]["imageFiller"] = json!("fit");
        if let Some(bg) = background {
            page["background"] = json!(bg);
        }
        Ok(Json(page))
    })
}

pub(crate) async fn seasons(
    State(app): App,
    Path(show): Path<String>,
    Query(query): Query<PlayerQuery>,
) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let db = app.database();
        let episodes = episodes(&db, &app.profile, Some(&show))?;
        let first = episodes.first().ok_or(StatusCode::NOT_FOUND)?;
        let title = &first.show;
        let has_poster = first.has_show_poster;
        let mut counts = BTreeMap::<u32, (usize, usize)>::new();
        for e in &episodes {
            let entry = counts.entry(e.season).or_default();
            entry.0 += 1;
            if e.watched {
                entry.1 += 1;
            }
        }
        let items = counts
            .into_iter()
            .map(|(season, (count, watched))| {
                let mut item = json!({
                    "title": season_label(season),
                    "titleFooter": format!("{count} episodes"),
                    "icon": "video-library",
                    "action": format!("content:{}/msx/show/{show}/{season}?player={}", app.base, query.navigation())
                });
                apply_plex_progress(&mut item, 0.0, None, count > 0 && watched == count);
                item
            })
            .collect();
        let mut page = grid_page(title, items, Grid::Shows.per_page(&db).map_err(internal)?);
        if has_poster {
            page["background"] = json!(format!("{}/media/show-poster/{show}", app.base));
        }
        Ok(Json(page))
    })
}

fn season_label(season: u32) -> String {
    if season == 0 {
        "Specials".into()
    } else {
        format!("Season {season}")
    }
}

pub(crate) async fn season(
    State(app): App,
    Path((show, season)): Path<(String, u32)>,
    Query(query): Query<PlayerQuery>,
) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let db = app.database();
        let episodes: Vec<_> = episodes(&db, &app.profile, Some(&show))?
            .into_iter()
            .filter(|e| e.season == season)
            .collect();
        let first = episodes.first().ok_or(StatusCode::NOT_FOUND)?;
        let title = format!("{} · {}", first.show, season_label(season));
        let has_poster = first.has_show_poster;
        let all_watched = episodes.iter().all(|e| e.watched);
        let mut items = Vec::new();
        for e in episodes {
            let play = format!(
                "content:{}/msx/details/{}?player={}",
                app.base,
                e.id,
                query.navigation()
            );
            let mut item = json!({"title":format!("E{:02} · {}",e.number,e.title),
            "titleFooter":playback_footer(e.position,e.watched,None), "action":play});
            apply_plex_progress(&mut item, e.position, e.duration, e.watched);
            if app.shield_series.is_some()
                && (query.shield || query.player == crate::tv::Player::Vlc)
            {
                let tracks: BTreeMap<String, crate::catalog::Subtitle> =
                    serde_json::from_str(&e.sidecars).map_err(internal)?;
                if !tracks.is_empty() {
                    let options: Vec<_> = tracks
                        .into_iter()
                        .map(|(key, track)| {
                            json!({
                                "title":track.label, "action": format!("{play}&subtitle={key}")
                            })
                        })
                        .collect();
                    item["options"] = json!({"headline":"Play with subtitles","items":options});
                }
            }
            items.push(item);
        }
        let label = if all_watched {
            "Mark season unwatched"
        } else {
            "Mark season watched"
        };
        items.push(json!({"title":label,"icon":"check","color":PLEX_PANEL,"action":crate::details::watched_action(&app.base,&format!("show/{show}"),all_watched,Some(season))}));
        let mut page = grid_page(&title, items, Grid::Shows.per_page(&db).map_err(internal)?);
        if has_poster {
            page["background"] = json!(format!("{}/media/show-poster/{show}", app.base));
        }
        Ok(Json(page))
    })
}

pub(crate) fn next(db: &Connection, id: &str) -> ApiResult<Option<String>> {
    db.query_row(
        "SELECT n.id FROM movies c JOIN movies n
           ON json_extract(n.metadata,'$.series.show_id') = json_extract(c.metadata,'$.series.show_id')
         WHERE c.id=?1 AND
           (json_extract(n.metadata,'$.series.season'),json_extract(n.metadata,'$.series.episode')) >
           (json_extract(c.metadata,'$.series.season'),json_extract(c.metadata,'$.series.episode'))
           AND (json_extract(c.metadata,'$.series.season') > 0 OR json_extract(n.metadata,'$.series.season')=0)
         ORDER BY json_extract(n.metadata,'$.series.season'),json_extract(n.metadata,'$.series.episode'), n.id LIMIT 1",
        [id], |row| row.get(0),
    ).optional().map_err(internal)
}
