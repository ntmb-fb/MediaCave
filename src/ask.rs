use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    catalog,
    tv::{
        ApiResult, App, PLEX_CTA, PLEX_PANEL, PLEX_SURFACE, apply_plex_progress, internal,
        playback_footer,
    },
};

const LIFETIME: Duration = Duration::from_secs(300);
static SEARCHES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

#[derive(Default)]
pub(crate) struct Sessions(Mutex<HashMap<Uuid, Session>>);

enum Stage {
    Input,
    Working,
    Ready(Value),
    Delivered,
}

struct Session {
    touched: Instant,
    shield: bool,
    stage: Stage,
    turns: Vec<crate::assistant::Turn>,
}

impl Session {
    fn live(&self) -> bool {
        self.touched.elapsed() < LIFETIME
    }
}

#[derive(Deserialize)]
pub(crate) struct Begin {
    shield: bool,
}

pub(crate) async fn begin(State(app): App, Json(args): Json<Begin>) -> ApiResult<Json<Value>> {
    let mut sessions = app.ask.0.lock().map_err(internal)?;
    sessions.retain(|_, session| session.live());
    if sessions.len() >= 32 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let id = Uuid::new_v4();
    sessions.insert(
        id,
        Session {
            touched: Instant::now(),
            shield: args.shield,
            stage: Stage::Input,
            turns: Vec::new(),
        },
    );
    Ok(Json(json!({"id":id.simple().to_string()})))
}

pub(crate) async fn keyboard() -> Html<&'static str> {
    Html(include_str!("msx/ask.html"))
}

pub(crate) async fn plugin() -> Html<&'static str> {
    Html(include_str!("msx/ask-plugin.html"))
}

pub(crate) async fn phone_qr(State(app): App, Path(id): Path<String>) -> ApiResult<Response> {
    let id = Uuid::parse_str(&id).map_err(|_| StatusCode::NOT_FOUND)?;
    {
        let sessions = app.ask.0.lock().map_err(internal)?;
        sessions
            .get(&id)
            .filter(|session| session.live())
            .ok_or(StatusCode::NOT_FOUND)?;
    }
    let link = format!("{}/msx/ask.html?phone=1#{}", app.base, id.simple());
    let png = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<u8>> {
        let code = qrcode::QrCode::new(link.as_bytes())?;
        let qr = code
            .render::<image::Luma<u8>>()
            .min_dimensions(320, 320)
            .build();
        let mut png = std::io::Cursor::new(Vec::new());
        qr.write_to(&mut png, image::ImageFormat::Png)?;
        Ok(png.into_inner())
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    Ok(([(header::CONTENT_TYPE, "image/png")], png).into_response())
}

#[derive(Deserialize)]
pub(crate) struct Submission {
    query: String,
}

pub(crate) async fn submit(
    State(app): App,
    Path(id): Path<String>,
    Json(args): Json<Submission>,
) -> ApiResult<StatusCode> {
    let id = Uuid::parse_str(&id).map_err(|_| StatusCode::NOT_FOUND)?;
    let question = args.query.trim();
    if question.is_empty() || question.chars().count() > 500 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let permit = SEARCHES
        .try_acquire()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let (shield, turns) = {
        let mut sessions = app.ask.0.lock().map_err(internal)?;
        sessions.retain(|_, session| session.live());
        let session = sessions.get_mut(&id).ok_or(StatusCode::NOT_FOUND)?;
        if !matches!(session.stage, Stage::Input) {
            return Err(StatusCode::CONFLICT);
        }
        session.stage = Stage::Working;
        session.touched = Instant::now();
        (session.shield, session.turns.clone())
    };
    let question = question.to_owned();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let result = search(&app, id, shield, &turns, &question);
        if let Ok(mut sessions) = app.ask.0.lock()
            && let Some(session) = sessions.get_mut(&id)
        {
            let (page, turn) = result.unwrap_or_else(|error| {
                eprintln!("Ask MediaCave search failed: {error}");
                (
                    no_results(
                        &app.base,
                        id,
                        shield,
                        "Could not load the catalog",
                        "Try again in Ask MediaCave.",
                    ),
                    None,
                )
            });
            if let Some(turn) = turn {
                if session.turns.len() == 4 {
                    session.turns.remove(0);
                }
                session.turns.push(turn);
            }
            session.stage = Stage::Ready(page);
            session.touched = Instant::now();
        }
    });
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn follow_up(State(app): App, Path(id): Path<String>) -> ApiResult<StatusCode> {
    let id = Uuid::parse_str(&id).map_err(|_| StatusCode::NOT_FOUND)?;
    let mut sessions = app.ask.0.lock().map_err(internal)?;
    sessions.retain(|_, session| session.live());
    let session = sessions.get_mut(&id).ok_or(StatusCode::NOT_FOUND)?;
    if !matches!(session.stage, Stage::Delivered) {
        return Err(StatusCode::CONFLICT);
    }
    session.stage = Stage::Input;
    session.touched = Instant::now();
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn results(State(app): App, Path(id): Path<String>) -> ApiResult<Response> {
    let id = Uuid::parse_str(&id).map_err(|_| StatusCode::NOT_FOUND)?;
    let mut sessions = app.ask.0.lock().map_err(internal)?;
    sessions.retain(|_, session| session.live());
    let session = sessions.get_mut(&id).ok_or(StatusCode::NOT_FOUND)?;
    if matches!(session.stage, Stage::Ready(_))
        && let Stage::Ready(page) = std::mem::replace(&mut session.stage, Stage::Delivered)
    {
        return Ok(Json(page).into_response());
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

fn search(
    app: &crate::tv::Pilot,
    id: Uuid,
    shield: bool,
    turns: &[crate::assistant::Turn],
    question: &str,
) -> anyhow::Result<(Value, Option<crate::assistant::Turn>)> {
    let client = crate::assistant::client(&app.database())?;
    let mut note = None;
    if let Some(client) = client {
        match client.answer(&app.db_path, &app.profile, turns, question) {
            Ok(answer) => {
                let db = app.database();
                let mut cards = Vec::new();
                let reply = answer.text.to_lowercase();
                let mut entries = Vec::new();
                for id in &answer.movies {
                    entries.extend(catalog::entries(&db, &app.profile, Some(id))?);
                }
                entries.sort_by_key(|entry| !reply.contains(&entry.movie.title.to_lowercase()));
                for (index, entry) in entries.into_iter().take(8).enumerate() {
                    let x = index % 4 * 3;
                    let y = if index < 4 { 3 } else { 4 };
                    let mut item = result_card(&app.base, shield, entry);
                    item["layout"] = json!(format!("{x},{y},3,1"));
                    cards.push(item);
                }
                let mut items = vec![
                    json!({"type":"space","layout":"0,0,12,3","color":PLEX_PANEL,"round":true,"text":display_text(&answer.text)}),
                ];
                items.extend(cards);
                items.push(follow_up_tile(&app.base, id, shield, "0,5,4,1"));
                let page =
                    json!({"type":"pages","headline":"Ask MediaCave","pages":[{"items":items}]});
                return Ok((
                    page,
                    Some(crate::assistant::Turn {
                        question: question.to_owned(),
                        answer: answer.text,
                    }),
                ));
            }
            Err(error) => {
                eprintln!("Ask MediaCave provider error: {error:#}");
                note = Some(
                    "The AI provider did not answer. Check its key, model and quota in Settings.",
                );
            }
        }
    }
    let filters = Filters::from_speech(question);
    let entries = catalog::entries(&app.database(), &app.profile, None)?;
    let mut cards: Vec<_> = entries
        .into_iter()
        .filter(|entry| filters.matches(entry))
        .take(24)
        .map(|entry| result_card(&app.base, shield, entry))
        .collect();
    let page = if cards.is_empty() {
        no_results(
            &app.base,
            id,
            shield,
            "No matching movies",
            note.unwrap_or("Try the title or a shorter request."),
        )
    } else {
        let mut follow = follow_up_tile(&app.base, id, shield, "0,0,3,2");
        follow
            .as_object_mut()
            .expect("result tile")
            .remove("layout");
        cards.insert(0, follow);
        let headline = if note.is_some() {
            "Local search · AI unavailable"
        } else {
            "Search results"
        };
        crate::tv::page(headline, cards)
    };
    Ok((page, None))
}

fn display_text(text: &str) -> String {
    text.replace('{', "(")
        .replace('}', ")")
        .replace('\n', "{br}")
}

fn follow_up_tile(base: &str, id: Uuid, shield: bool, layout: &str) -> Value {
    let mode = if shield { "shield" } else { "tv" };
    json!({"type":"button","layout":layout,"color":PLEX_CTA,"icon":"mic","round":true,
        "title":"Ask again","label":"Ask again",
        "action":format!("content:request:interaction:follow-{mode}-{}@{base}/msx/ask-plugin.html",id.simple())})
}

fn no_results(base: &str, id: Uuid, shield: bool, headline: &str, message: &str) -> Value {
    json!({"type":"pages","headline":"Search results","pages":[{"items":[
        {"type":"space","layout":"0,0,12,3","color":PLEX_PANEL,"round":true,"headline":headline,"text":message},
        follow_up_tile(base,id,shield,"0,4,4,1")
    ]}]})
}

fn result_card(base: &str, shield: bool, entry: catalog::CatalogEntry) -> Value {
    let mut item = json!({"type":"separate","color":PLEX_SURFACE,"round":true,"title":entry.movie.title,
        "titleFooter":playback_footer(entry.playback.position_seconds, entry.playback.watched, entry.movie.year),
        "action":format!("content:{base}/msx/details/{}?player=html5x&shield={shield}",entry.movie.id)});
    apply_plex_progress(
        &mut item,
        entry.playback.position_seconds,
        entry.playback.duration_seconds,
        entry.playback.watched,
    );
    item
}

pub(crate) struct Filters {
    words: Vec<String>,
    runtime: Option<u32>,
    unwatched: bool,
    genre: Option<&'static str>,
}

/// Words that carry no title or filter meaning in a spoken or typed request.
const FILLER: &[&str] = &[
    "please",
    "find",
    "show",
    "me",
    "recommend",
    "suggest",
    "a",
    "an",
    "the",
    "some",
    "any",
    "movie",
    "movies",
    "film",
    "films",
    "i",
    "want",
    "to",
    "watch",
    "something",
    "that",
    "is",
    "are",
    "for",
    "tonight",
    "can",
    "you",
    "give",
    "with",
    "which",
    "what",
    "good",
    "one",
    "starring",
    "featuring",
    "actor",
    "actress",
    "stars",
];

/// Parses a duration such as `90 min`, `1h30min`, `1:30`, `1.5 hours`,
/// `two hours` or `an hour and a half`, and returns it in minutes.
fn duration_minutes(caps: &regex::Captures) -> Option<u32> {
    fn number(raw: &str) -> Option<f64> {
        match raw {
            "a" | "an" | "one" => Some(1.0),
            "two" => Some(2.0),
            "three" => Some(3.0),
            n => n.replace(',', ".").parse().ok(),
        }
    }
    if let (Some(h), Some(m)) = (caps.name("ch"), caps.name("cm")) {
        return Some(h.as_str().parse::<u32>().ok()? * 60 + m.as_str().parse::<u32>().ok()?);
    }
    if let Some(h) = caps.name("h") {
        let mut minutes = number(h.as_str())? * 60.0;
        if caps.name("half").is_some() {
            minutes += 30.0;
        }
        if let Some(m) = caps.name("hm") {
            minutes += m.as_str().parse::<f64>().ok()?;
        }
        return Some(minutes.round() as u32);
    }
    caps.name("m")?.as_str().parse().ok()
}

impl Filters {
    pub(crate) fn from_speech(query: &str) -> Self {
        static RUNTIME: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(concat!(
                r"\b(?:under|less than|shorter than|below|at most|max(?:imum)?|within|up to|no (?:more|longer) than)\s+",
                r"(?:",
                r"(?P<ch>\d{1,2}):(?P<cm>\d{2})",
                r"|(?P<h>\d+(?:[.,]\d+)?|an?|one|two|three)\s*(?:hours?|hrs?|h)",
                r"(?:\s*(?:and\s+)?(?P<half>a\s+half)",
                r"|\s*(?:and\s+)?(?P<hm>\d{1,2})\s*(?:minutes?|mins?|m)?\b)?",
                r"|(?P<m>\d{1,3})\s*(?:minutes?|mins?|m)\b",
                r")"
            ))
            .unwrap()
        });
        let lower = query.to_lowercase();
        let runtime = RUNTIME.captures(&lower).and_then(|c| duration_minutes(&c));
        let rest = RUNTIME.replace_all(&lower, " ");
        let normalized = rest
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let mut words: Vec<_> = normalized
            .split_whitespace()
            .filter(|word| !FILLER.contains(word))
            .map(str::to_owned)
            .collect();
        let unwatched = words.iter().any(|word| word == "unwatched");
        words.retain(|word| word != "unwatched");
        let genre = [
            "Action",
            "Adventure",
            "Animation",
            "Comedy",
            "Crime",
            "Drama",
            "Family",
            "Fantasy",
            "Horror",
            "Mystery",
            "Romance",
            "Thriller",
            "Western",
        ]
        .into_iter()
        .find(|genre| words.len() == 1 && words[0].eq_ignore_ascii_case(genre));
        if genre.is_some() {
            words.clear();
        }
        if words.is_empty() && genre.is_none() && runtime.is_none() && !unwatched {
            words = normalized.split_whitespace().map(str::to_owned).collect();
        }
        Self {
            words,
            runtime,
            unwatched,
            genre,
        }
    }

    pub(crate) fn matches(&self, entry: &catalog::CatalogEntry) -> bool {
        let movie = &entry.movie;
        let title = movie.title.to_lowercase();
        (!self.unwatched || !entry.playback.watched)
            && self.runtime.is_none_or(|limit| {
                movie
                    .runtime_minutes
                    .is_some_and(|minutes| minutes <= limit)
            })
            && self
                .genre
                .is_none_or(|genre| movie.genres.iter().any(|g| g.eq_ignore_ascii_case(genre)))
            && (self.words.iter().all(|word| title.contains(word))
                || movie.has_actor(&self.words.join(" ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_runtime_limits_in_many_forms() {
        for (query, minutes) in [
            ("find a movie under 1h30min", 90),
            ("Find a movie under 1h30", 90),
            ("movies under 90 min", 90),
            ("less than 1:45", 105),
            ("under 1.5 hours", 90),
            ("under two hours", 120),
            ("shorter than an hour and a half", 90),
            ("at most 1 hour 20 minutes", 80),
        ] {
            let filters = Filters::from_speech(query);
            assert_eq!(filters.runtime, Some(minutes), "{query}");
            assert!(filters.words.is_empty(), "{query}: {:?}", filters.words);
        }
    }

    #[test]
    fn keeps_title_genre_and_unwatched_filters() {
        let f = Filters::from_speech("Find an unwatched thriller under two hours");
        assert_eq!(
            (f.runtime, f.unwatched, f.genre),
            (Some(120), true, Some("Thriller"))
        );
        let f = Filters::from_speech("Marco Polo");
        assert_eq!(f.words, ["marco", "polo"]);
        assert_eq!(f.runtime, None);
    }

    #[test]
    fn finds_movies_by_actor() {
        let entry = |title: &str, cast: &[&str]| -> catalog::CatalogEntry {
            catalog::CatalogEntry {
                movie: serde_json::from_value(json!({
                    "id": title, "title": title, "year": null, "runtime_minutes": 100,
                    "overview": null, "director": null, "cast": cast
                }))
                .unwrap(),
                playback: catalog::Playback::default(),
            }
        };
        let big = entry("Big", &["Tom Hanks", "Elizabeth Perkins"]);
        let volver = entry("Volver", &["Penélope Cruz"]);
        for query in ["movies with Tom Hanks", "starring tom hanks", "Hanks"] {
            let f = Filters::from_speech(query);
            assert!(f.matches(&big), "{query}");
            assert!(!f.matches(&volver), "{query}");
        }
        assert!(Filters::from_speech("a movie with Penelope Cruz").matches(&volver));
        assert!(!Filters::from_speech("Tom Hanks under 90 min").matches(&big));
        // Words must all fit one actor, not two different ones.
        assert!(!Filters::from_speech("Tom Perkins").matches(&big));
    }

    #[test]
    fn follow_up_preserves_shield_mode() {
        let id = Uuid::nil();
        let shield_tile = follow_up_tile("http://example.test", id, true, "0,0,3,2");
        let tv_tile = follow_up_tile("http://example.test", id, false, "0,0,3,2");
        assert!(
            shield_tile["action"]
                .as_str()
                .unwrap()
                .contains(&format!("follow-shield-{}@", id.simple()))
        );
        assert!(
            tv_tile["action"]
                .as_str()
                .unwrap()
                .contains(&format!("follow-tv-{}@", id.simple()))
        );
        let empty = no_results("http://example.test", id, true, "None", "Try again");
        assert!(
            empty["pages"][0]["items"][1]["action"]
                .as_str()
                .unwrap()
                .contains("follow-shield-")
        );
    }
}
