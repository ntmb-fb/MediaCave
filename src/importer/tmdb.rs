use super::digest;
use anyhow::{Result, bail, ensure};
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
    let lower = title.to_ascii_lowercase();
    results.iter().max_by_key(|item| {
        let name = item[name_key]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let exact = i32::from(name == lower);
        let item_year = item[date_key]
            .as_str()
            .and_then(|d| d.get(..4))
            .and_then(|y| y.parse::<u16>().ok());
        let year_match = i32::from(year.is_some() && item_year == year);
        (exact, year_match)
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
    let detail = get_json(&format!("/movie/{id}?append_to_response=credits"), api_key)?;
    let mut info = json!({});
    if let Some(title) = detail["title"].as_str().filter(|s| !s.is_empty()) {
        info["title"] = json!(title);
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
    let cast: Vec<&str> = detail["credits"]["cast"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["name"].as_str())
        .filter(|s| !s.is_empty())
        .take(8)
        .collect();
    if !cast.is_empty() {
        info["cast"] = json!(cast);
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
    Ok(Some(TmdbMovie {
        tmdb_id: id,
        imdb_id,
        poster_path,
        backdrop_path,
        info,
    }))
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
    if let Some(cached) = read_cache::<TmdbMovie>(db, &cache_key, "movie") {
        return cached;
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
    let enc = utf8_percent_encode(&query, NON_ALPHANUMERIC).to_string();
    let result = match get_json(
        &format!("/search/tv?query={enc}&include_adult=false"),
        api_key,
    ) {
        Ok(data) => {
            let results = data["results"].as_array().cloned().unwrap_or_default();
            if let Some(best) = pick_best(&results, &query, year, "first_air_date", "name")
                && let Some(id) = best["id"].as_u64()
            {
                let mut info = json!({});
                if let Some(name) = best["name"].as_str().filter(|s| !s.is_empty()) {
                    info["title"] = json!(name);
                }
                if let Some(overview) = best["overview"].as_str().filter(|s| !s.is_empty()) {
                    info["overview"] = json!(overview);
                }
                if let Some(y) = best["first_air_date"]
                    .as_str()
                    .and_then(|d| d.get(..4))
                    .and_then(|y| y.parse::<u16>().ok())
                {
                    info["year"] = json!(y);
                }
                let poster_path = best["poster_path"]
                    .as_str()
                    .filter(|p| valid_image_path(p))
                    .map(str::to_owned);
                let show = TmdbShow {
                    tmdb_id: id,
                    poster_path,
                    info,
                };
                if let Ok(payload) = serde_json::to_string(&show) {
                    write_cache(db, &cache_key, "tv", Some(id), Some(&payload));
                }
                Some(show)
            } else {
                write_cache(db, &cache_key, "tv", None, None);
                None
            }
        }
        Err(error) => {
            eprintln!("TMDB TV lookup unavailable for {query}: {error}");
            None
        }
    };
    thread::sleep(Duration::from_millis(40));
    result
}

pub(crate) fn fetch_image(tmdb_path: &str, kind: ImageKind, dest: &Path) -> Result<()> {
    ensure!(valid_image_path(tmdb_path), "Invalid TMDB image path");
    let size = match kind {
        ImageKind::Poster => "w500",
        ImageKind::Backdrop => "w1280",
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
}
