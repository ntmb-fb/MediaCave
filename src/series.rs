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
    tv::{ApiResult, App, PlayerQuery, grid_page, internal, playback_footer},
};

struct Episode {
    id: String,
    show_id: String,
    show: String,
    season: u32,
    number: u32,
    title: String,
    position: f64,
    watched: bool,
    sidecars: String,
}

fn episodes(db: &Connection, profile: &str, show_id: Option<&str>) -> ApiResult<Vec<Episode>> {
    let mut stmt = db.prepare(
        "SELECT id, json_extract(metadata,'$.series.show_id'), json_extract(metadata,'$.series.show'),
                json_extract(metadata,'$.series.season'), json_extract(metadata,'$.series.episode'),
                json_extract(metadata,'$.title'), coalesce(position,0), coalesce(watched,0),
                coalesce(json_extract(assets,'$.sidecars'),'{}')
         FROM movies JOIN film_assets USING(id) LEFT JOIN playback ON movie=id AND profile=?1
         WHERE json_extract(metadata,'$.series') IS NOT NULL
           AND (?2 IS NULL OR json_extract(metadata,'$.series.show_id')=?2)
         ORDER BY 3 COLLATE NOCASE, 4, 5, id"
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
        let mut shows = BTreeMap::new();
        for e in episodes(&db, &app.profile, None)? {
            shows.entry((e.show.to_lowercase(),e.show_id.clone())).or_insert_with(|| json!({
            "title": e.show, "icon": "live-tv",
            "action": format!("content:{}/msx/show/{}/details?player={}", app.base, e.show_id, query.navigation())
        }));
        }
        Ok(Json(grid_page(
            "TV Shows",
            shows.into_values().collect(),
            Grid::Shows.per_page(&db).map_err(internal)?,
        )))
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
        let title = &episodes.first().ok_or(StatusCode::NOT_FOUND)?.show;
        let mut counts = BTreeMap::<u32, usize>::new();
        for e in &episodes {
            *counts.entry(e.season).or_default() += 1;
        }
        let items = counts.into_iter().map(|(season, count)| json!({
        "title": season_label(season), "titleFooter": format!("{count} episodes"),
        "action": format!("content:{}/msx/show/{show}/{season}?player={}", app.base, query.navigation())
    })).collect();
        Ok(Json(grid_page(
            title,
            items,
            Grid::Shows.per_page(&db).map_err(internal)?,
        )))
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
        let title = format!(
            "{} · {}",
            episodes.first().ok_or(StatusCode::NOT_FOUND)?.show,
            season_label(season)
        );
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
        items.push(json!({"title":label,"icon":"check","action":crate::details::watched_action(&app.base,&format!("show/{show}"),all_watched,Some(season))}));
        Ok(Json(grid_page(
            &title,
            items,
            Grid::Shows.per_page(&db).map_err(internal)?,
        )))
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
