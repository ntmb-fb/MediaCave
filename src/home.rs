use std::path::Path;

use axum::{
    Json,
    extract::{Query, State},
};
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::{
    catalog::Movie,
    tv::{
        ApiResult, App, PLEX_CTA, PLEX_GOLD, PLEX_MUTED, PLEX_PANEL, PLEX_SURFACE, Pilot,
        PlayerQuery, apply_plex_progress, asset_url, internal, playback_footer,
    },
};

struct Title {
    movie: Movie,
    position: f64,
    duration: Option<f64>,
    watched: bool,
    poster: Option<String>,
    backdrop: Option<String>,
}

fn shelf(app: &Pilot, db: &Connection, continuing: bool) -> anyhow::Result<Vec<Title>> {
    let order = if continuing {
        "p.last_played DESC, m.metadata->>'title' COLLATE NOCASE, m.id LIMIT 4"
    } else {
        "a.added_at DESC, m.metadata->>'title' COLLATE NOCASE, m.id LIMIT 8"
    };
    let mut statement = db.prepare(&format!(
        "SELECT m.metadata, coalesce(p.position,0), p.duration, coalesce(p.watched,0),
                coalesce(f.assets->>'poster', CASE WHEN f.assets->>'jellyfin_tag' IS NOT NULL THEN 'primary.jpg' END),
                coalesce(f.assets->>'backdrop', CASE WHEN f.assets->>'jellyfin_backdrop_tag' IS NOT NULL THEN 'backdrop.jpg' END),
                s.id, s.poster IS NOT NULL
         FROM movies m
         LEFT JOIN playback p ON p.movie=m.id AND p.profile=?1
         LEFT JOIN movie_added a ON a.id=m.id
         LEFT JOIN film_assets f ON f.id=m.id
         LEFT JOIN shows s ON s.id=m.metadata->>'$.series.show_id'
         WHERE CASE WHEN ?2 THEN p.position >= 1 AND p.watched=0
                    ELSE m.metadata->>'series' IS NULL END
         ORDER BY {order}"
    ))?;
    let rows = statement.query_map((&app.profile, continuing), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get::<_, bool>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, Option<String>>(5)?,
            row.get::<_, Option<String>>(6)?,
            row.get::<_, bool>(7)?,
        ))
    })?;
    rows.map(|row| {
        let (
            data,
            position,
            duration,
            watched,
            imported_poster,
            imported_backdrop,
            show,
            has_show_poster,
        ) = row?;
        let movie: Movie = serde_json::from_str(&data)?;
        let id = &movie.id;
        let pilot = app.library.movies.get(id);
        let poster = pilot
            .and_then(|files| files.poster.as_deref())
            .or_else(|| imported_poster.as_deref().map(Path::new))
            .map(|path| asset_url(app, "poster", id, path))
            .or_else(|| {
                show.filter(|_| has_show_poster)
                    .map(|show| format!("{}/media/show-poster/{show}", app.base))
            });
        let backdrop = pilot
            .and_then(|files| files.backdrop.as_deref())
            .or_else(|| imported_backdrop.as_deref().map(Path::new))
            .map(|path| asset_url(app, "backdrop", id, path));
        Ok(Title {
            movie,
            position,
            duration,
            watched,
            poster,
            backdrop,
        })
    })
    .collect()
}

pub(crate) fn ambient_backdrop(app: &Pilot, db: &Connection) -> Option<String> {
    shelf(app, db, true)
        .ok()
        .and_then(|items| items.into_iter().next())
        .or_else(|| {
            shelf(app, db, false)
                .ok()
                .and_then(|items| items.into_iter().next())
        })
        .and_then(|title| title.backdrop.or(title.poster))
}

fn details(app: &Pilot, query: &PlayerQuery, title: &Title) -> String {
    format!(
        "content:{}/msx/details/{}?player={}",
        app.base,
        title.movie.id,
        query.navigation()
    )
}

fn heading(title: &str, row: u8, offset: &str) -> Value {
    json!({"type":"space", "layout":format!("0,{row},12,1"), "offset":offset, "headline":title})
}

fn featured(app: &Pilot, query: &PlayerQuery, title: &Title) -> Vec<Value> {
    let movie = &title.movie;
    let mut facts = Vec::new();
    facts.extend(
        movie
            .year
            .map(|year| format!("{{col:{PLEX_GOLD}}}{year}{{col}}")),
    );
    facts.extend(movie.genres.first().map(|genre| {
        let escaped = genre.replace('{', "(").replace('}', ")");
        format!("{{col:{PLEX_MUTED}}}{escaped}{{col}}")
    }));
    facts.extend(
        movie
            .runtime_minutes
            .map(|minutes| format!("{{col:{PLEX_MUTED}}}{minutes} min{{col}}")),
    );
    let mut items = vec![
        json!({"type":"space","layout":"0,0,6,1","offset":"0,0,0,0",
            "centration":"text","headline":movie.title,"text":facts.join(" · ")}),
        json!({"type":"button","layout":"0,1,3,1","offset":"0,0.05,0,-0.32",
            "round":true,"color":PLEX_CTA,"icon":"play-arrow",
            "label":if title.position >= 1.0 {"Resume"} else {"Play"},
            "action":format!("execute:{}/msx/play/{}?player={}",app.base,movie.id,query.navigation()),
            "focus":true}),
        json!({"type":"button","layout":"3,1,3,1","offset":"0,0.05,0,-0.32",
            "round":true,"color":PLEX_PANEL,"icon":"info-outline",
            "label":"Details","action":details(app,query,title)}),
    ];
    if let Some(image) = title.backdrop.as_ref().or(title.poster.as_ref()) {
        items.insert(
            0,
            json!({"type":"space","layout":"6,0,6,2","offset":"0,0,0,-0.28",
            "round":true,"color":PLEX_SURFACE,
            "image":image,"imageFiller":if title.backdrop.is_some() {"cover"} else {"fit"}}),
        );
    }
    items
}

fn tile(
    app: &Pilot,
    query: &PlayerQuery,
    title: &Title,
    index: usize,
    continuing: bool,
) -> [Value; 2] {
    let (layout, offset, label_layout, label_offset) = if continuing {
        let x = index * 3;
        (
            format!("{x},3,3,1"),
            "0,-0.76,0,0.24",
            format!("{x},4,3,1"),
            "0,-0.54,0,-0.58",
        )
    } else {
        let x = index * 3 / 2;
        let (art, label) = if index.is_multiple_of(2) {
            ("0,-0.71,0.5,0.25", "-1,1.49,0.5,-0.58")
        } else {
            ("0.5,-0.71,0.5,0.25", "-0.5,1.49,0.5,-0.58")
        };
        (format!("{x},5,1,1"), art, format!("{},4,1,1", x + 1), label)
    };
    let details_action = details(app, query, title);
    let mut item = json!({
        "type":"default", "layout":layout, "offset":offset, "round":true,
        "imageLabel":title.movie.title, "action":details_action, "imageFiller":"fit", "color":PLEX_SURFACE
    });
    let image = if continuing {
        title.backdrop.as_ref().or(title.poster.as_ref())
    } else {
        title.poster.as_ref()
    };
    if let Some(url) = image {
        item["image"] = json!(url);
    } else {
        item["icon"] = json!("movie");
    }
    if continuing {
        if title.backdrop.is_some() {
            item["imageFiller"] = json!("cover");
        }
        item["action"] = json!(format!(
            "execute:{}/msx/play/{}?player={}",
            app.base,
            title.movie.id,
            query.navigation()
        ));
        item["options"] =
            json!({"headline":"Playback","items":[{"title":"Details","action":details_action}]});
        if let Some(duration) = title.duration.filter(|d| d.is_finite() && *d > 0.0) {
            apply_plex_progress(&mut item, title.position, Some(duration), false);
        } else {
            item["stamp"] = json!(playback_footer(title.position, false, None));
            item["stampColor"] = json!(PLEX_SURFACE);
        }
    } else {
        apply_plex_progress(&mut item, title.position, title.duration, title.watched);
    }
    let caption = json!({"type":"space","layout":label_layout,"offset":label_offset,
        "headline":title.movie.title, "truncation":"headline"});
    [item, caption]
}

pub(crate) async fn page(
    State(app): App,
    Query(query): Query<PlayerQuery>,
) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let db = app.database();
        let continuing = shelf(&app, &db, true).map_err(internal)?;
        let recent = shelf(&app, &db, false).map_err(internal)?;
        drop(db);
        let featured_title = continuing.first().or_else(|| recent.first());
        let mut items = if let Some(title) = featured_title {
            featured(&app, &query, title)
        } else {
            vec![heading("No movies yet", 0, "0,0,0,0")]
        };

        items.push(heading("Continue Watching", 2, "0,-0.22,0,-0.6"));
        if continuing.is_empty() {
            items.push(
                json!({"type":"space","layout":"0,3,12,1","offset":"0,-0.76,0,0",
                "text":format!("{{col:{PLEX_MUTED}}}Movies and episodes in progress appear here.{{col}}")}),
            );
        } else {
            items.extend(
                continuing
                    .iter()
                    .enumerate()
                    .flat_map(|(i, title)| tile(&app, &query, title, i, true)),
            );
        }
        items.push(json!({"type":"space", "layout":"11,3,1,1", "offset":"-11,0.86,11,-0.56", "headline":"Recently Added"}));
        items.extend(
            recent
                .iter()
                .enumerate()
                .flat_map(|(i, title)| tile(&app, &query, title, i, false)),
        );
        let mut root = json!({
            "type":"pages",
            "headline":format!("{{col:{PLEX_GOLD}}}Media{{col}}Cave"),
            "pages":[{"items":items}]
        });
        if let Some(bg) = featured_title.and_then(|t| t.backdrop.as_ref().or(t.poster.as_ref())) {
            root["background"] = json!(bg);
        }
        Ok(Json(root))
    })
}
