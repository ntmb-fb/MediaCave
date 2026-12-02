use super::digest;
use crate::tv::{ApiResult, Pilot, internal};
use anyhow::{Result, bail, ensure};
use axum::http::StatusCode;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy)]
pub(crate) enum ImageKind {
    Poster,
    Backdrop,
    /// A small cast portrait.
    Profile,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TmdbMovie {
    pub tmdb_id: u64,
    pub imdb_id: Option<String>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub info: Value,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TmdbShow {
    pub tmdb_id: u64,
    pub poster_path: Option<String>,
    pub info: Value,
}

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .into()
});

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn api_base() -> String {
    std::env::var("MEDIACAVE_TMDB_BASE_URL")
        .unwrap_or_else(|_| "https://api.themoviedb.org/3".to_owned())
        .trim_end_matches('/')
        .to_owned()
}

fn image_base() -> String {
    std::env::var("MEDIACAVE_TMDB_IMAGE_BASE_URL")
        .unwrap_or_else(|_| "https://image.tmdb.org/t/p".to_owned())
        .trim_end_matches('/')
        .to_owned()
}

fn is_bearer_token(key: &str) -> bool {
    key.contains('.') || key.len() > 40
}

fn get_json(path_and_query: &str, api_key: &str) -> Result<Value> {
    let base = api_base();
    let bearer = is_bearer_token(api_key);
    let url = if bearer {
        format!("{base}{path_and_query}")
    } else {
        let sep = if path_and_query.contains('?') {
            '&'
        } else {
            '?'
        };
        let encoded_key = utf8_percent_encode(api_key, NON_ALPHANUMERIC);
        format!("{base}{path_and_query}{sep}api_key={encoded_key}")
    };
    let mut req = AGENT.get(&url).header("Accept", "application/json");
    if bearer {
        req = req.header("Authorization", &format!("Bearer {api_key}"));
    }
    let mut response = req
        .call()
        .map_err(|e| anyhow::anyhow!("TMDB HTTP error: {e:?}"))?;
    ensure!(
        response.status().is_success(),
        "TMDB returned HTTP {}",
        response.status()
    );
    let bytes = response
        .body_mut()
        .with_config()
        .limit(4 * 1024 * 1024)
        .read_to_vec()?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub(crate) fn valid_image_path(path: &str) -> bool {
    path.starts_with('/')
        && (5..=128).contains(&path.len())
        && !path.contains("..")
        && path[1..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'.'))
}

pub(crate) fn cache_file(artwork: &Path, kind: ImageKind, tmdb_path: &str) -> PathBuf {
    let prefix = match kind {
        ImageKind::Poster => "poster",
        ImageKind::Backdrop => "backdrop",
        ImageKind::Profile => "profile",
    };
    artwork.join(format!("tmdb-{prefix}-{}.jpg", &digest(tmdb_path)[..24]))
}

static PAREN_YEAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\(\[]\s*((?:19|20)[0-9]{2})\s*[\)\]]").unwrap());
static BRACKET_BLOCK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[^\]]*\]").unwrap());
static WORD_YEAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b((?:19|20)[0-9]{2})\b").unwrap());
static JUNK_TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:2160p|1080p|720p|480p|4k|uhd|bluray|blu-ray|bdrip|brrip|web-dl|webdl|webrip|hdtv|dvdrip|remux|x264|x265|h\.?264|h\.?265|hevc|av1|aac|ac3|eac3|dts(?:-hd)?|truehd|atmos|hdr10\+?|hdr|dolby\.?vision|dv|remastered|extended|unrated|directors\.?cut|proper|repack|10bit)\b",
    )
    .unwrap()
});

fn clean_raw_title(raw: &str) -> (String, Option<u16>) {
    let mut detected_year = PAREN_YEAR
        .captures(raw)
        .and_then(|c| c[1].parse::<u16>().ok());
    let without_brackets = BRACKET_BLOCK.replace_all(raw, " ");
    let spaced = without_brackets.replace(['.', '_'], " ");
    let mut work = PAREN_YEAR.replace_all(&spaced, " ").into_owned();
    if let Some(m) = JUNK_TAG.find(&work) {
        work.truncate(m.start());
    }
    if detected_year.is_none()
        && let Some(m) = WORD_YEAR.captures(&work)
        && let Some(mat) = m.get(1)
        && mat.start() > 0
    {
        detected_year = mat.as_str().parse::<u16>().ok();
        work.truncate(mat.start());
    }
    let cleaned = work
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_owned();
    (cleaned, detected_year)
}

pub(crate) fn parse_query(
    raw_title: &str,
    explicit_year: Option<u16>,
    fallback_dir: Option<&str>,
) -> (String, Option<u16>) {
    let (mut query, mut year) = clean_raw_title(raw_title);
    year = explicit_year.or(year);
    let generic = matches!(
        query.to_ascii_lowercase().as_str(),
        "" | "movie" | "video" | "film" | "index"
    );
    if generic && let Some(dir) = fallback_dir {
        let (dir_query, dir_year) = clean_raw_title(dir);
        if !dir_query.is_empty() {
            query = dir_query;
            year = year.or(dir_year);
        }
    }
    (query, year)
}

fn read_cache<T: for<'de> Deserialize<'de>>(
    db: &Connection,
    cache_key: &str,
    kind: &str,
) -> Option<Option<T>> {
    let row: Option<(Option<i64>, Option<String>, i64)> = db
        .query_row(
            "SELECT tmdb_id, payload, fetched_at FROM tmdb_cache WHERE cache_key=?1 AND kind=?2",
            [cache_key, kind],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .ok()?;
    let (tmdb_id, payload, fetched_at) = row?;
    if tmdb_id.is_some()
        && let Some(json) = payload
        && let Ok(parsed) = serde_json::from_str::<T>(&json)
    {
        return Some(Some(parsed));
    }
    if tmdb_id.is_none() && now_unix() - fetched_at < 7 * 86400 {
        return Some(None);
    }
    None
}

fn write_cache(
    db: &Connection,
    cache_key: &str,
    kind: &str,
    tmdb_id: Option<u64>,
    payload: Option<&str>,
) {
    let _ = db.execute(
        "INSERT OR REPLACE INTO tmdb_cache(cache_key, kind, tmdb_id, payload, fetched_at) VALUES(?1,?2,?3,?4,?5)",
        params![
            cache_key,
            kind,
            tmdb_id.map(|id| id as i64),
            payload,
            now_unix(),
        ],
    );
}

fn pick_best<'a>(
    results: &'a [Value],
    title: &str,
    year: Option<u16>,
    date_key: &str,
    name_key: &str,
) -> Option<&'a Value> {
    let lower = title.trim().to_ascii_lowercase();
    let orig_key = if name_key == "title" {
        "original_title"
    } else {
        "original_name"
    };
    results
        .iter()
        .enumerate()
        .max_by_key(|(idx, item)| {
            let name = item[name_key]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let orig = item[orig_key]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let exact = i32::from(name == lower || orig == lower);
            let item_year = item[date_key]
                .as_str()
                .and_then(|d| d.get(..4))
                .and_then(|y| y.parse::<u16>().ok());
            let year_match = i32::from(year.is_some() && item_year == year);
            let popularity = item["popularity"]
                .as_f64()
                .filter(|v| v.is_finite() && *v > 0.0)
                .map_or(0u64, |v| (v * 100.0).round() as u64);
            (exact, year_match, popularity, std::cmp::Reverse(*idx))
        })
        .map(|(_, item)| item)
}

fn fetch_movie_by_id(api_key: &str, id: u64) -> Result<TmdbMovie> {
    let detail = get_json(&format!("/movie/{id}?append_to_response=credits"), api_key)?;
    let mut info = json!({});
    if let Some(title) = detail["title"].as_str().filter(|s| !s.is_empty()) {
        info["title"] = json!(title);
    }
    if let Some(original_title) = detail["original_title"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        info["original_title"] = json!(original_title);
    }
    if let Some(original_language) = detail["original_language"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        info["original_language"] = json!(original_language);
    }
    if let Some(overview) = detail["overview"].as_str().filter(|s| !s.is_empty()) {
        info["overview"] = json!(overview);
    }
    if let Some(y) = detail["release_date"]
        .as_str()
        .and_then(|d| d.get(..4))
        .and_then(|y| y.parse::<u16>().ok())
    {
        info["year"] = json!(y);
    }
    if let Some(runtime) = detail["runtime"].as_u64().filter(|&r| r > 0) {
        info["runtime_minutes"] = json!(runtime);
    }
    let genres: Vec<&str> = detail["genres"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|g| g["name"].as_str())
        .filter(|s| !s.is_empty())
        .collect();
    if !genres.is_empty() {
        info["genres"] = json!(genres);
    }
    let directors: Vec<&str> = detail["credits"]["crew"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["job"] == "Director")
        .filter_map(|c| c["name"].as_str())
        .filter(|s| !s.is_empty())
        .collect();
    if !directors.is_empty() {
        info["director"] = json!(directors.join(", "));
    }
    let people: Vec<(&str, Option<&str>)> = detail["credits"]["cast"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let name = c["name"].as_str().filter(|s| !s.is_empty())?;
            let photo = c["profile_path"].as_str().filter(|p| valid_image_path(p));
            Some((name, photo))
        })
        .take(10)
        .collect();
    if !people.is_empty() {
        let cast: Vec<&str> = people.iter().map(|(name, _)| *name).collect();
        let photos: serde_json::Map<String, Value> = people
            .iter()
            .filter_map(|(name, photo)| Some(((*name).to_owned(), json!((*photo)?))))
            .collect();
        info["cast"] = json!(cast);
        info["cast_photos"] = Value::Object(photos);
    }
    let poster_path = detail["poster_path"]
        .as_str()
        .filter(|p| valid_image_path(p))
        .map(str::to_owned);
    let backdrop_path = detail["backdrop_path"]
        .as_str()
        .filter(|p| valid_image_path(p))
        .map(str::to_owned);
    let imdb_id = detail["imdb_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Ok(TmdbMovie {
        tmdb_id: id,
        imdb_id,
        poster_path,
        backdrop_path,
        info,
    })
}

fn search_movie(api_key: &str, query: &str, year: Option<u16>) -> Result<Option<TmdbMovie>> {
    let enc = utf8_percent_encode(query, NON_ALPHANUMERIC).to_string();
    let mut results = if let Some(y) = year {
        let data = get_json(
            &format!("/search/movie?query={enc}&include_adult=false&year={y}"),
            api_key,
        )?;
        data["results"].as_array().cloned().unwrap_or_default()
    } else {
        Vec::new()
    };
    if results.is_empty() {
        let data = get_json(
            &format!("/search/movie?query={enc}&include_adult=false"),
            api_key,
        )?;
        results = data["results"].as_array().cloned().unwrap_or_default();
    }
    let Some(best) = pick_best(&results, query, year, "release_date", "title") else {
        return Ok(None);
    };
    let Some(id) = best["id"].as_u64() else {
        return Ok(None);
    };
    Ok(Some(fetch_movie_by_id(api_key, id)?))
}

/// Returns true for a cached movie from before MediaCave stored cast portraits.
/// The importer then fetches the movie again, one time.
fn lacks_cast_photos(movie: Option<&TmdbMovie>) -> bool {
    movie.is_some_and(|m| m.info.get("cast").is_some() && m.info.get("cast_photos").is_none())
}

pub(crate) fn override_for(db: &Connection, item_id: &str, kind: &str) -> Option<u64> {
    db.query_row(
        "SELECT tmdb_id FROM tmdb_overrides WHERE item_id=?1 AND kind=?2",
        [item_id, kind],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .ok()
    .flatten()
    .and_then(|id| u64::try_from(id).ok())
}

pub fn lookup_movie_by_id(db: &Connection, api_key: &str, tmdb_id: u64) -> Option<TmdbMovie> {
    let cache_key = format!("movie-id:{tmdb_id}");
    let cached = read_cache::<TmdbMovie>(db, &cache_key, "movie");
    if let Some(hit) = &cached
        && (api_key.is_empty() || !lacks_cast_photos(hit.as_ref()))
    {
        return hit.clone();
    }
    if api_key.is_empty() {
        return None;
    }
    let result = match fetch_movie_by_id(api_key, tmdb_id) {
        Ok(movie) => {
            if let Ok(payload) = serde_json::to_string(&movie) {
                write_cache(db, &cache_key, "movie", Some(movie.tmdb_id), Some(&payload));
            }
            Some(movie)
        }
        Err(error) => {
            eprintln!("TMDB movie lookup by ID {tmdb_id} unavailable: {error}");
            cached.flatten()
        }
    };
    thread::sleep(Duration::from_millis(40));
    result
}

pub fn lookup_movie(
    db: &Connection,
    api_key: &str,
    raw_title: &str,
    explicit_year: Option<u16>,
    fallback_dir: Option<&str>,
) -> Option<TmdbMovie> {
    if api_key.is_empty() {
        return None;
    }
    let (query, year) = parse_query(raw_title, explicit_year, fallback_dir);
    if query.is_empty() {
        return None;
    }
    let cache_key = format!(
        "movie:{}:{}",
        query.to_ascii_lowercase(),
        year.map_or_else(String::new, |y| y.to_string())
    );
    let cached = read_cache::<TmdbMovie>(db, &cache_key, "movie");
    if let Some(hit) = &cached
        && !lacks_cast_photos(hit.as_ref())
    {
        return hit.clone();
    }
    let result = match search_movie(api_key, &query, year) {
        Ok(movie) => {
            if let Some(ref m) = movie
                && let Ok(payload) = serde_json::to_string(m)
            {
                write_cache(db, &cache_key, "movie", Some(m.tmdb_id), Some(&payload));
            } else if movie.is_none() {
                write_cache(db, &cache_key, "movie", None, None);
            }
            movie
        }
        Err(error) => {
            eprintln!("TMDB movie lookup unavailable for {query}: {error}");
            cached.flatten()
        }
    };
    thread::sleep(Duration::from_millis(40));
    result
}

fn parse_show_info(detail: &Value) -> (Value, Option<String>) {
    let mut info = json!({});
    if let Some(name) = detail["name"].as_str().filter(|s| !s.is_empty()) {
        info["title"] = json!(name);
    }
    if let Some(original_name) = detail["original_name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        info["original_title"] = json!(original_name);
    }
    if let Some(original_language) = detail["original_language"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        info["original_language"] = json!(original_language);
    }
    if let Some(overview) = detail["overview"].as_str().filter(|s| !s.is_empty()) {
        info["overview"] = json!(overview);
    }
    if let Some(y) = detail["first_air_date"]
        .as_str()
        .and_then(|d| d.get(..4))
        .and_then(|y| y.parse::<u16>().ok())
    {
        info["year"] = json!(y);
    }
    let genres: Vec<&str> = detail["genres"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|g| g["name"].as_str())
        .filter(|s| !s.is_empty())
        .collect();
    if !genres.is_empty() {
        info["genres"] = json!(genres);
    }
    let poster_path = detail["poster_path"]
        .as_str()
        .filter(|p| valid_image_path(p))
        .map(str::to_owned);
    (info, poster_path)
}

fn fetch_show_by_id(api_key: &str, id: u64) -> Result<TmdbShow> {
    let detail = get_json(&format!("/tv/{id}"), api_key)?;
    let (info, poster_path) = parse_show_info(&detail);
    Ok(TmdbShow {
        tmdb_id: id,
        poster_path,
        info,
    })
}

fn search_show(api_key: &str, query: &str, year: Option<u16>) -> Result<Option<TmdbShow>> {
    let enc = utf8_percent_encode(query, NON_ALPHANUMERIC).to_string();
    let mut results = if let Some(y) = year {
        let data = get_json(
            &format!("/search/tv?query={enc}&include_adult=false&first_air_date_year={y}"),
            api_key,
        )?;
        data["results"].as_array().cloned().unwrap_or_default()
    } else {
        Vec::new()
    };
    if results.is_empty() {
        let data = get_json(
            &format!("/search/tv?query={enc}&include_adult=false"),
            api_key,
        )?;
        results = data["results"].as_array().cloned().unwrap_or_default();
    }
    let Some(best) = pick_best(&results, query, year, "first_air_date", "name") else {
        return Ok(None);
    };
    let Some(id) = best["id"].as_u64() else {
        return Ok(None);
    };
    let (info, poster_path) = parse_show_info(best);
    Ok(Some(TmdbShow {
        tmdb_id: id,
        poster_path,
        info,
    }))
}

pub fn lookup_show_by_id(db: &Connection, api_key: &str, tmdb_id: u64) -> Option<TmdbShow> {
    let cache_key = format!("tv-id:{tmdb_id}");
    if let Some(cached) = read_cache::<TmdbShow>(db, &cache_key, "tv") {
        return cached;
    }
    if api_key.is_empty() {
        return None;
    }
    let result = match fetch_show_by_id(api_key, tmdb_id) {
        Ok(show) => {
            if let Ok(payload) = serde_json::to_string(&show) {
                write_cache(db, &cache_key, "tv", Some(show.tmdb_id), Some(&payload));
            }
            Some(show)
        }
        Err(error) => {
            eprintln!("TMDB TV lookup by ID {tmdb_id} unavailable: {error}");
            None
        }
    };
    thread::sleep(Duration::from_millis(40));
    result
}

pub fn lookup_show(db: &Connection, api_key: &str, show_title: &str) -> Option<TmdbShow> {
    if api_key.is_empty() {
        return None;
    }
    let (query, year) = parse_query(show_title, None, None);
    if query.is_empty() {
        return None;
    }
    let cache_key = format!(
        "tv:{}:{}",
        query.to_ascii_lowercase(),
        year.map_or_else(String::new, |y| y.to_string())
    );
    if let Some(cached) = read_cache::<TmdbShow>(db, &cache_key, "tv") {
        return cached;
    }
    let result = match search_show(api_key, &query, year) {
        Ok(show) => {
            if let Some(ref s) = show
                && let Ok(payload) = serde_json::to_string(s)
            {
                write_cache(db, &cache_key, "tv", Some(s.tmdb_id), Some(&payload));
            } else if show.is_none() {
                write_cache(db, &cache_key, "tv", None, None);
            }
            show
        }
        Err(error) => {
            eprintln!("TMDB TV lookup unavailable for {query}: {error}");
            None
        }
    };
    thread::sleep(Duration::from_millis(40));
    result
}

fn parse_direct_tmdb_id(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = trimmed
        .strip_prefix('#')
        .or_else(|| trimmed.strip_prefix("tmdb:"))
        .or_else(|| trimmed.strip_prefix("TMDB:"))
        .map(str::trim)
        .unwrap_or(trimmed);
    if !candidate.is_empty() && candidate.bytes().all(|b| b.is_ascii_digit()) {
        return candidate.parse::<u64>().ok().filter(|&id| id > 0);
    }
    static TMDB_URL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)themoviedb\.org/(?:movie|tv)/([0-9]+)\b").unwrap());
    TMDB_URL
        .captures(trimmed)
        .and_then(|c| c[1].parse::<u64>().ok())
        .filter(|&id| id > 0)
}

fn candidate_json(
    tmdb_id: u64,
    title: &str,
    original_title: Option<&str>,
    year: Option<u16>,
    overview: Option<&str>,
    poster_path: Option<&str>,
) -> Value {
    let poster = poster_path.filter(|p| valid_image_path(p)).map(|p| {
        format!(
            "/tv/api/tmdb-thumb?path={}",
            utf8_percent_encode(p, NON_ALPHANUMERIC)
        )
    });
    json!({
        "tmdb_id": tmdb_id,
        "title": title,
        "original_title": original_title,
        "year": year,
        "overview": overview,
        "poster": poster,
    })
}

pub(crate) fn search_candidates(
    app: &Pilot,
    kind: &str,
    raw_query: &str,
    explicit_year: Option<u16>,
) -> ApiResult<Value> {
    if !matches!(kind, "movie" | "tv") {
        return Err(StatusCode::BAD_REQUEST);
    }
    let tmdb_key = {
        let db = app.database();
        crate::connections::tmdb_config(&db).map_err(internal)?.0
    };
    if tmdb_key.is_empty() {
        return Ok(json!({
            "status": "no_key",
            "message": "Add a TMDB API key in Settings to search TMDB.",
            "results": [],
        }));
    }
    if let Some(direct_id) = parse_direct_tmdb_id(raw_query) {
        let item = if kind == "movie" {
            fetch_movie_by_id(&tmdb_key, direct_id).map(|m| {
                candidate_json(
                    m.tmdb_id,
                    m.info["title"].as_str().unwrap_or_default(),
                    m.info["original_title"].as_str(),
                    m.info["year"].as_u64().map(|y| y as u16),
                    m.info["overview"].as_str(),
                    m.poster_path.as_deref(),
                )
            })
        } else {
            fetch_show_by_id(&tmdb_key, direct_id).map(|s| {
                candidate_json(
                    s.tmdb_id,
                    s.info["title"].as_str().unwrap_or_default(),
                    s.info["original_title"].as_str(),
                    s.info["year"].as_u64().map(|y| y as u16),
                    s.info["overview"].as_str(),
                    s.poster_path.as_deref(),
                )
            })
        };
        return match item {
            Ok(c) => Ok(json!({ "status": "ok", "results": [c] })),
            Err(_) => Ok(json!({
                "status": "not_found",
                "message": format!("No TMDB {kind} found for #{direct_id}."),
                "results": [],
            })),
        };
    }
    let (query, year) = parse_query(raw_query, explicit_year, None);
    if query.is_empty() {
        return Ok(json!({
            "status": "ok",
            "results": [],
        }));
    }
    let enc = utf8_percent_encode(&query, NON_ALPHANUMERIC).to_string();
    let (endpoint, year_param, name_key, orig_key, date_key) = if kind == "movie" {
        (
            "/search/movie",
            "year",
            "title",
            "original_title",
            "release_date",
        )
    } else {
        (
            "/search/tv",
            "first_air_date_year",
            "name",
            "original_name",
            "first_air_date",
        )
    };
    let fetched = (|| -> Result<Vec<Value>> {
        let mut results = if let Some(y) = year {
            let data = get_json(
                &format!("{endpoint}?query={enc}&include_adult=false&{year_param}={y}"),
                &tmdb_key,
            )?;
            data["results"].as_array().cloned().unwrap_or_default()
        } else {
            Vec::new()
        };
        if results.is_empty() {
            let data = get_json(
                &format!("{endpoint}?query={enc}&include_adult=false"),
                &tmdb_key,
            )?;
            results = data["results"].as_array().cloned().unwrap_or_default();
        }
        Ok(results)
    })();
    let raw_results = match fetched {
        Ok(r) => r,
        Err(err) => {
            return Ok(json!({
                "status": "error",
                "message": format!("TMDB search failed: {err}"),
                "results": [],
            }));
        }
    };
    let items: Vec<Value> = raw_results
        .iter()
        .filter_map(|item| {
            let tmdb_id = item["id"].as_u64()?;
            let title = item[name_key].as_str().filter(|s| !s.is_empty())?;
            let orig = item[orig_key]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(title));
            let y = item[date_key]
                .as_str()
                .and_then(|d| d.get(..4))
                .and_then(|s| s.parse::<u16>().ok());
            let overview = item["overview"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            Some(candidate_json(
                tmdb_id,
                title,
                orig,
                y,
                overview,
                item["poster_path"].as_str(),
            ))
        })
        .take(10)
        .collect();
    Ok(json!({
        "status": if items.is_empty() { "not_found" } else { "ok" },
        "message": if items.is_empty() { Some("No matching entries found on TMDB.") } else { None },
        "results": items,
    }))
}

pub(crate) enum TmdbFetchOutcome {
    NoApiKey,
    NotFound,
    Error(String),
    Saved { tmdb_id: u64, title: String },
}

fn resolve_movie_nfo(film_root: Option<&Path>, video_rel: &Path) -> Option<String> {
    let root = film_root?;
    let resolved_video = super::resolve(root, video_rel).ok()?;
    let dir = resolved_video.parent()?;
    let stem_lower = resolved_video.file_stem()?.to_str()?.to_lowercase();
    let exact_name = format!("{stem_lower}.nfo");
    let mut fallback = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name == exact_name {
            return super::metadata::nfo(&entry.path());
        }
        if name == "movie.nfo" {
            fallback = Some(entry.path());
        }
    }
    fallback.and_then(|p| super::metadata::nfo(&p))
}

pub(crate) fn show_folder_name(db: &Connection, show_id: &str) -> Option<String> {
    let rel: String = db
        .query_row(
            "SELECT e.path FROM episode_sources e
             JOIN movies m ON m.id=e.id
             WHERE json_extract(m.metadata,'$.series.show_id')=?1
             LIMIT 1",
            [show_id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()?;
    Path::new(&rel)
        .iter()
        .next()
        .and_then(|p| p.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Make TMDB artwork replace local artwork for a pinned movie match.
/// A missing TMDB image keeps the local file.
pub(crate) fn prefer_tmdb_art(assets: &mut Value, poster: Option<&str>, backdrop: Option<&str>) {
    for (local, tmdb, path) in [
        ("poster", "tmdb_poster", poster),
        ("backdrop", "tmdb_backdrop", backdrop),
    ] {
        let Some(obj) = assets.as_object_mut() else {
            return;
        };
        match path.filter(|p| valid_image_path(p)) {
            Some(p) => {
                obj.remove(local);
                obj.insert(tmdb.to_owned(), json!(p));
            }
            None => {
                obj.remove(tmdb);
            }
        }
    }
}

pub(crate) fn fetch_movie_now(
    app: &Pilot,
    id: &str,
    explicit_tmdb_id: Option<u64>,
) -> ApiResult<TmdbFetchOutcome> {
    if id.starts_with("personal-") {
        return Err(StatusCode::NOT_FOUND);
    }
    let (tmdb_key, raw_assets) = {
        let db = app.database();
        let (tmdb_key, _) = crate::connections::tmdb_config(&db).map_err(internal)?;
        let raw_assets: String = db
            .query_row("SELECT assets FROM film_assets WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .optional()
            .map_err(internal)?
            .ok_or(StatusCode::NOT_FOUND)?;
        (tmdb_key, raw_assets)
    };
    if tmdb_key.is_empty() {
        return Ok(TmdbFetchOutcome::NoApiKey);
    }
    let assets: Value = serde_json::from_str(&raw_assets).map_err(internal)?;
    if assets["series"] == true {
        return Err(StatusCode::BAD_REQUEST);
    }
    let video_rel_str = assets["video"]
        .as_str()
        .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    let video_path = Path::new(video_rel_str);
    let nfo = if explicit_tmdb_id.is_some() {
        None
    } else {
        resolve_movie_nfo(app.film.as_deref(), video_path)
    };
    let doc = nfo
        .as_deref()
        .and_then(|n| roxmltree::Document::parse(n).ok());

    let (cache_key, fallback_title, hit) = if let Some(tid) = explicit_tmdb_id {
        let movie = match fetch_movie_by_id(&tmdb_key, tid) {
            Ok(m) => Some(m),
            Err(err) => return Ok(TmdbFetchOutcome::Error(err.to_string())),
        };
        (format!("movie-id:{tid}"), format!("#{tid}"), movie)
    } else {
        let local_meta = super::metadata::metadata(video_path, doc.as_ref(), id, None);
        let fallback_dir = video_path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty());
        let (query, year) = parse_query(
            local_meta["title"].as_str().unwrap_or_default(),
            local_meta["year"].as_u64().map(|y| y as u16),
            fallback_dir,
        );
        if query.is_empty() {
            return Ok(TmdbFetchOutcome::NotFound);
        }
        let cache_key = format!(
            "movie:{}:{}",
            query.to_ascii_lowercase(),
            year.map_or_else(String::new, |y| y.to_string())
        );
        let hit = match search_movie(&tmdb_key, &query, year) {
            Ok(movie) => movie,
            Err(err) => return Ok(TmdbFetchOutcome::Error(err.to_string())),
        };
        (cache_key, query, hit)
    };

    let mut db = app.database();
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    if let Some(ref m) = hit {
        if let Ok(payload) = serde_json::to_string(m) {
            write_cache(&tx, &cache_key, "movie", Some(m.tmdb_id), Some(&payload));
            write_cache(
                &tx,
                &format!("movie-id:{}", m.tmdb_id),
                "movie",
                Some(m.tmdb_id),
                Some(&payload),
            );
        }
        // A manual fetch pins the match, so later imports keep it and its artwork.
        tx.execute(
            "INSERT OR REPLACE INTO tmdb_overrides(item_id, kind, tmdb_id) VALUES(?1, 'movie', ?2)",
            params![id, m.tmdb_id as i64],
        )
        .map_err(internal)?;
        let details = super::metadata::metadata(video_path, doc.as_ref(), id, Some(&m.info));
        let cur_assets_raw: String = tx
            .query_row("SELECT assets FROM film_assets WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .map_err(internal)?;
        let mut cur_assets: Value = serde_json::from_str(&cur_assets_raw).map_err(internal)?;
        cur_assets["tmdb_id"] = json!(m.tmdb_id);
        if let Some(imdb) = &m.imdb_id {
            cur_assets["imdb_id"] = json!(imdb);
        } else if let Some(obj) = cur_assets.as_object_mut() {
            obj.remove("imdb_id");
        }
        prefer_tmdb_art(
            &mut cur_assets,
            m.poster_path.as_deref(),
            m.backdrop_path.as_deref(),
        );
        tx.execute(
            "UPDATE movies SET metadata=?1 WHERE id=?2",
            params![details.to_string(), id],
        )
        .map_err(internal)?;
        tx.execute(
            "UPDATE film_assets SET assets=?1 WHERE id=?2",
            params![cur_assets.to_string(), id],
        )
        .map_err(internal)?;
        tx.commit().map_err(internal)?;
        let _ = db.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
        Ok(TmdbFetchOutcome::Saved {
            tmdb_id: m.tmdb_id,
            title: details["title"]
                .as_str()
                .unwrap_or(&fallback_title)
                .to_owned(),
        })
    } else {
        write_cache(&tx, &cache_key, "movie", None, None);
        tx.commit().map_err(internal)?;
        Ok(TmdbFetchOutcome::NotFound)
    }
}

pub(crate) fn fetch_show_now(
    app: &Pilot,
    show_id: &str,
    explicit_tmdb_id: Option<u64>,
) -> ApiResult<TmdbFetchOutcome> {
    let (tmdb_key, meta_json, poster_col, folder_name) = {
        let db = app.database();
        let (tmdb_key, _) = crate::connections::tmdb_config(&db).map_err(internal)?;
        let row: (String, Option<String>) = db
            .query_row(
                "SELECT metadata, poster FROM shows WHERE id=?1",
                [show_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(internal)?
            .ok_or(StatusCode::NOT_FOUND)?;
        let folder = show_folder_name(&db, show_id);
        (tmdb_key, row.0, row.1, folder)
    };
    if tmdb_key.is_empty() {
        return Ok(TmdbFetchOutcome::NoApiKey);
    }
    let existing_meta: Value = serde_json::from_str(&meta_json).map_err(internal)?;
    let (cache_key, fallback_title, hit) = if let Some(tid) = explicit_tmdb_id {
        let show = match fetch_show_by_id(&tmdb_key, tid) {
            Ok(s) => Some(s),
            Err(err) => return Ok(TmdbFetchOutcome::Error(err.to_string())),
        };
        (format!("tv-id:{tid}"), format!("#{tid}"), show)
    } else {
        let raw_title = folder_name
            .as_deref()
            .or_else(|| existing_meta["title"].as_str())
            .unwrap_or(show_id)
            .to_owned();
        let (query, year) = parse_query(&raw_title, None, None);
        if query.is_empty() {
            return Ok(TmdbFetchOutcome::NotFound);
        }
        let cache_key = format!(
            "tv:{}:{}",
            query.to_ascii_lowercase(),
            year.map_or_else(String::new, |y| y.to_string())
        );
        let hit = match search_show(&tmdb_key, &query, year) {
            Ok(show) => show,
            Err(err) => return Ok(TmdbFetchOutcome::Error(err.to_string())),
        };
        (cache_key, query, hit)
    };

    let mut db = app.database();
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    if let Some(ref s) = hit {
        if let Ok(payload) = serde_json::to_string(s) {
            write_cache(&tx, &cache_key, "tv", Some(s.tmdb_id), Some(&payload));
            write_cache(
                &tx,
                &format!("tv-id:{}", s.tmdb_id),
                "tv",
                Some(s.tmdb_id),
                Some(&payload),
            );
        }
        // A manual fetch pins the match, so later imports keep it and its poster.
        tx.execute(
            "INSERT OR REPLACE INTO tmdb_overrides(item_id, kind, tmdb_id) VALUES(?1, 'tv', ?2)",
            params![show_id, s.tmdb_id as i64],
        )
        .map_err(internal)?;
        let mut meta = if explicit_tmdb_id.is_some() {
            json!({ "id": show_id, "title": fallback_title })
        } else {
            existing_meta
        };
        if let Some(fields) = s.info.as_object() {
            for (k, v) in fields {
                meta[k] = v.clone();
            }
        }
        meta["id"] = json!(show_id);
        // The user asked for TMDB info, so the TMDB poster replaces a local one.
        let next_poster = s
            .poster_path
            .as_deref()
            .filter(|p| valid_image_path(p))
            .map(|p| format!("tmdb:{p}"))
            .or(poster_col);
        tx.execute(
            "UPDATE shows SET metadata=?1, poster=?2 WHERE id=?3",
            params![meta.to_string(), next_poster, show_id],
        )
        .map_err(internal)?;
        tx.commit().map_err(internal)?;
        let _ = db.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
        Ok(TmdbFetchOutcome::Saved {
            tmdb_id: s.tmdb_id,
            title: meta["title"].as_str().unwrap_or(&fallback_title).to_owned(),
        })
    } else {
        write_cache(&tx, &cache_key, "tv", None, None);
        tx.commit().map_err(internal)?;
        Ok(TmdbFetchOutcome::NotFound)
    }
}

pub(crate) fn fetch_image(tmdb_path: &str, kind: ImageKind, dest: &Path) -> Result<()> {
    ensure!(valid_image_path(tmdb_path), "Invalid TMDB image path");
    let size = match kind {
        ImageKind::Poster => "w500",
        ImageKind::Backdrop => "w1280",
        ImageKind::Profile => "w185",
    };
    let url = format!("{}/{size}{tmdb_path}", image_base());
    let mut response = AGENT.get(&url).call()?;
    ensure!(response.status().is_success(), "TMDB image request failed");
    let bytes = response
        .body_mut()
        .with_config()
        .limit(5 * 1024 * 1024)
        .read_to_vec()?;
    if bytes.starts_with(&[255, 216, 255]) {
        std::fs::write(dest, bytes)?;
        return Ok(());
    }
    if bytes.starts_with(&[137, 80, 78, 71]) {
        image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)?
            .into_rgb8()
            .save_with_format(dest, image::ImageFormat::Jpeg)?;
        return Ok(());
    }
    bail!("Invalid image format from TMDB")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_clean_movie_queries_and_folder_fallback() {
        assert_eq!(
            parse_query("The.Matrix.1999.2160p.UHD.BluRay.x265-GROUP", None, None),
            ("The Matrix".into(), Some(1999))
        );
        assert_eq!(
            parse_query("Dune Part Two (2024) [1080p WEB-DL]", None, None),
            ("Dune Part Two".into(), Some(2024))
        );
        assert_eq!(
            parse_query("movie", None, Some("Spirited Away (2001)")),
            ("Spirited Away".into(), Some(2001))
        );
    }

    #[test]
    fn validates_tmdb_image_paths() {
        assert!(valid_image_path("/abc123_XYZ-01.jpg"));
        assert!(!valid_image_path("abc123.jpg"));
        assert!(!valid_image_path("/../secret.jpg"));
        assert!(!valid_image_path("/bad path.jpg"));
    }

    #[test]
    fn pinned_tmdb_art_replaces_local_files() {
        let mut assets =
            json!({"video": "a.mkv", "poster": "a/poster.jpg", "backdrop": "a/fanart.jpg"});
        prefer_tmdb_art(&mut assets, Some("/new.jpg"), None);
        assert!(assets.get("poster").is_none());
        assert_eq!(assets["tmdb_poster"], "/new.jpg");
        assert_eq!(assets["backdrop"], "a/fanart.jpg");
        assert!(assets.get("tmdb_backdrop").is_none());

        let mut assets = json!({"poster": "a/poster.jpg", "tmdb_poster": "/old.jpg"});
        prefer_tmdb_art(&mut assets, Some("../bad.jpg"), None);
        assert_eq!(assets["poster"], "a/poster.jpg");
        assert!(assets.get("tmdb_poster").is_none());
    }

    #[test]
    fn picks_most_relevant_tmdb_match_instead_of_last_tie() {
        let results = vec![
            json!({"id": 60699, "name": "Marco Polo", "first_air_date": "2014-12-12", "popularity": 45.2}),
            json!({"id": 23456, "name": "Marco Polo", "first_air_date": "1982-05-16", "popularity": 3.1}),
            json!({"id": 99999, "name": "The Adventures of the Young Marco Polo", "first_air_date": "2013-01-01", "popularity": 5.0}),
        ];
        let best = pick_best(&results, "Marco Polo", None, "first_air_date", "name").unwrap();
        assert_eq!(best["id"], 60699);

        let equal_pop = vec![
            json!({"id": 1, "name": "Foo"}),
            json!({"id": 2, "name": "Foo"}),
        ];
        let first = pick_best(&equal_pop, "Foo", None, "first_air_date", "name").unwrap();
        assert_eq!(first["id"], 1);
    }

    #[test]
    fn parses_direct_tmdb_ids_and_urls() {
        assert_eq!(parse_direct_tmdb_id("60699"), Some(60699));
        assert_eq!(parse_direct_tmdb_id("#603"), Some(603));
        assert_eq!(parse_direct_tmdb_id("tmdb:60699"), Some(60699));
        assert_eq!(
            parse_direct_tmdb_id("https://www.themoviedb.org/tv/60699-marco-polo"),
            Some(60699)
        );
        assert_eq!(parse_direct_tmdb_id("Marco Polo 2014"), None);
    }
}
