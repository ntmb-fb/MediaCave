use crate::{
    catalog::{self, Movie},
    connections,
    importer::subtitles,
    tv::{ApiResult, App, Pilot, internal, msx_action},
};
use anyhow::{Context, Result, bail, ensure};
use axum::{
    Json,
    extract::{Path as RoutePath, State},
    http::StatusCode,
};
use flate2::read::DeflateDecoder;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::LazyLock,
    time::Duration,
};

const TARGET_LANGUAGES: [(&str, &str); 3] =
    [("da", "Dansk"), ("vi", "Tiếng Việt"), ("en", "English")];
const MAX_SUBTITLE_BYTES: usize = 2 * 1024 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 4 * 1024 * 1024;

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .max_redirects(2)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into()
});

fn opensubtitles_base() -> String {
    std::env::var("MEDIACAVE_OPENSUBTITLES_BASE_URL")
        .unwrap_or_else(|_| "https://api.opensubtitles.com/api/v1".to_owned())
        .trim_end_matches('/')
        .to_owned()
}

fn subdl_api_base() -> String {
    std::env::var("MEDIACAVE_SUBDL_BASE_URL")
        .unwrap_or_else(|_| "https://api.subdl.com/api/v1".to_owned())
        .trim_end_matches('/')
        .to_owned()
}

fn subdl_dl_base() -> String {
    std::env::var("MEDIACAVE_SUBDL_DOWNLOAD_BASE_URL")
        .unwrap_or_else(|_| "https://dl.subdl.com".to_owned())
        .trim_end_matches('/')
        .to_owned()
}

fn sum_u64_chunks(buf: &[u8]) -> u64 {
    let mut sum = 0u64;
    for chunk in buf.as_chunks::<8>().0 {
        sum = sum.wrapping_add(u64::from_le_bytes(*chunk));
    }
    sum
}

pub(crate) fn moviehash(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    ensure!(size >= 131_072, "File too small for moviehash");
    let mut buf = [0u8; 65_536];
    file.read_exact(&mut buf)?;
    let mut hash = size.wrapping_add(sum_u64_chunks(&buf));
    file.seek(SeekFrom::End(-65_536))?;
    file.read_exact(&mut buf)?;
    hash = hash.wrapping_add(sum_u64_chunks(&buf));
    Ok(format!("{hash:016x}"))
}

fn extract_subtitle_from_zip(zip_bytes: &[u8]) -> Result<(String, Vec<u8>)> {
    ensure!(zip_bytes.len() >= 22, "Invalid ZIP archive");
    let search_start = zip_bytes.len().saturating_sub(65_557);
    let eocd_pos = (search_start..=zip_bytes.len() - 22)
        .rev()
        .find(|&i| zip_bytes[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
        .context("Missing ZIP end of central directory")?;
    let total_entries =
        u16::from_le_bytes([zip_bytes[eocd_pos + 10], zip_bytes[eocd_pos + 11]]) as usize;
    let cd_offset =
        u32::from_le_bytes(zip_bytes[eocd_pos + 16..eocd_pos + 20].try_into().unwrap()) as usize;
    ensure!(cd_offset < eocd_pos, "Corrupt ZIP central directory");

    let mut pos = cd_offset;
    for _ in 0..total_entries {
        ensure!(
            pos + 46 <= eocd_pos && zip_bytes[pos..pos + 4] == [0x50, 0x4b, 0x01, 0x02],
            "Corrupt ZIP entry"
        );
        let method = u16::from_le_bytes([zip_bytes[pos + 10], zip_bytes[pos + 11]]);
        let comp_size =
            u32::from_le_bytes(zip_bytes[pos + 20..pos + 24].try_into().unwrap()) as usize;
        let uncomp_size =
            u32::from_le_bytes(zip_bytes[pos + 24..pos + 28].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes([zip_bytes[pos + 28], zip_bytes[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([zip_bytes[pos + 30], zip_bytes[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([zip_bytes[pos + 32], zip_bytes[pos + 33]]) as usize;
        let local_offset =
            u32::from_le_bytes(zip_bytes[pos + 42..pos + 46].try_into().unwrap()) as usize;
        ensure!(pos + 46 + name_len <= eocd_pos, "Truncated ZIP filename");
        let name = String::from_utf8_lossy(&zip_bytes[pos + 46..pos + 46 + name_len]).into_owned();
        pos += 46 + name_len + extra_len + comment_len;

        let lower = name.to_ascii_lowercase();
        let ext = if lower.ends_with(".vtt") {
            "vtt"
        } else if lower.ends_with(".srt") {
            "srt"
        } else {
            continue;
        };
        ensure!(
            uncomp_size <= MAX_SUBTITLE_BYTES && comp_size <= MAX_ARCHIVE_BYTES as usize,
            "Subtitle archive entry exceeds size limit"
        );
        ensure!(
            local_offset + 30 <= zip_bytes.len()
                && zip_bytes[local_offset..local_offset + 4] == [0x50, 0x4b, 0x03, 0x04],
            "Corrupt ZIP local header"
        );
        let l_name_len =
            u16::from_le_bytes([zip_bytes[local_offset + 26], zip_bytes[local_offset + 27]])
                as usize;
        let l_extra_len =
            u16::from_le_bytes([zip_bytes[local_offset + 28], zip_bytes[local_offset + 29]])
                as usize;
        let data_start = local_offset + 30 + l_name_len + l_extra_len;
        let data_end = data_start.saturating_add(comp_size);
        ensure!(data_end <= zip_bytes.len(), "Truncated ZIP entry data");
        let compressed = &zip_bytes[data_start..data_end];
        let out = match method {
            0 => compressed.to_vec(),
            8 => {
                let mut decoded = Vec::new();
                DeflateDecoder::new(compressed)
                    .take((MAX_SUBTITLE_BYTES + 1) as u64)
                    .read_to_end(&mut decoded)?;
                ensure!(
                    decoded.len() <= MAX_SUBTITLE_BYTES,
                    "Subtitle exceeds size limit"
                );
                decoded
            }
            _ => continue,
        };
        return Ok((ext.to_owned(), out));
    }
    bail!("No SRT or VTT file inside subtitle archive")
}

pub(crate) fn normalize_lang(raw: &str) -> Option<&'static str> {
    let lang = raw.trim().split(['-', '_']).next()?;
    match lang.to_ascii_lowercase().as_str() {
        "da" | "dan" | "danish" | "dk" => Some("da"),
        "vi" | "vie" | "vietnamese" | "vn" => Some("vi"),
        "en" | "eng" | "english" => Some("en"),
        _ => None,
    }
}

pub(crate) fn label_for(code: &str) -> &'static str {
    match code {
        "da" => "Dansk",
        "vi" => "Tiếng Việt",
        _ => "English",
    }
}

struct SearchTarget<'a> {
    movie_id: &'a str,
    title: &'a str,
    year: Option<u16>,
    tmdb_id: Option<u64>,
    imdb_id: Option<&'a str>,
    hash: Option<&'a str>,
    episode: bool,
    captions_dir: &'a Path,
}

fn fetch_opensubtitles(
    api_key: &str,
    missing: &[&str],
    target: &SearchTarget<'_>,
) -> Result<Vec<(String, String, String)>> {
    if api_key.is_empty() || missing.is_empty() {
        return Ok(Vec::new());
    }
    let base = opensubtitles_base();
    let langs = missing.join(",");
    let mut query = format!("languages={langs}");
    if target.episode {
        if target.hash.is_none() {
            return Ok(Vec::new());
        }
    } else if let Some(id) = target.tmdb_id {
        query.push_str(&format!("&tmdb_id={id}"));
    } else if let Some(imdb) = target
        .imdb_id
        .and_then(|s| s.strip_prefix("tt"))
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
    {
        query.push_str(&format!("&imdb_id={imdb}"));
    } else {
        query.push_str(&format!(
            "&query={}",
            utf8_percent_encode(target.title, NON_ALPHANUMERIC)
        ));
        if let Some(y) = target.year {
            query.push_str(&format!("&year={y}"));
        }
    }
    if let Some(h) = target.hash {
        query.push_str(&format!("&moviehash={h}"));
    }
    let mut res = AGENT
        .get(&format!("{base}/subtitles?{query}"))
        .header("Api-Key", api_key)
        .header(
            "User-Agent",
            concat!("MediaCave ", env!("CARGO_PKG_VERSION")),
        )
        .header("Accept", "application/json")
        .call()?;
    ensure!(res.status().is_success(), "OpenSubtitles search failed");
    let body: Value = serde_json::from_slice(
        &res.body_mut()
            .with_config()
            .limit(4 * 1024 * 1024)
            .read_to_vec()?,
    )?;
    let mut best_by_lang: BTreeMap<&'static str, (bool, u64, u64)> = BTreeMap::new();
    for item in body["data"].as_array().into_iter().flatten() {
        let attrs = &item["attributes"];
        let Some(lang) = attrs["language"].as_str().and_then(normalize_lang) else {
            continue;
        };
        if !missing.contains(&lang) {
            continue;
        }
        let Some(file_id) = attrs["files"]
            .as_array()
            .and_then(|files| files.first())
            .and_then(|f| f["file_id"].as_u64())
        else {
            continue;
        };
        let hash_match = attrs["moviehash_match"].as_bool().unwrap_or(false);
        if target.episode && !hash_match {
            continue;
        }
        let downloads = attrs["download_count"].as_u64().unwrap_or(0);
        best_by_lang
            .entry(lang)
            .and_modify(|cur| {
                if (hash_match, downloads) > (cur.0, cur.1) {
                    *cur = (hash_match, downloads, file_id);
                }
            })
            .or_insert((hash_match, downloads, file_id));
    }
    let mut saved = Vec::new();
    for (lang, (_, _, file_id)) in best_by_lang {
        let mut dl_res = AGENT
            .post(&format!("{base}/download"))
            .header("Api-Key", api_key)
            .header(
                "User-Agent",
                concat!("MediaCave ", env!("CARGO_PKG_VERSION")),
            )
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .send(serde_json::to_string(&json!({"file_id": file_id}))?)?;
        if !dl_res.status().is_success() {
            continue;
        }
        let dl_json: Value = serde_json::from_slice(
            &dl_res
                .body_mut()
                .with_config()
                .limit(1024 * 1024)
                .read_to_vec()?,
        )?;
        let Some(link) = dl_json["link"]
            .as_str()
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        else {
            continue;
        };
        let mut file_res = AGENT.get(link).call()?;
        if !file_res.status().is_success() {
            continue;
        }
        let bytes = file_res
            .body_mut()
            .with_config()
            .limit((MAX_SUBTITLE_BYTES + 1) as u64)
            .read_to_vec()?;
        let Ok(text) = subtitles::decode_bytes(&bytes) else {
            continue;
        };
        let ext = if text.trim_start().starts_with("WEBVTT") {
            "vtt"
        } else {
            "srt"
        };
        if let Ok(rel) =
            subtitles::save_fetched(target.captions_dir, target.movie_id, lang, &text, ext)
        {
            saved.push((lang.to_owned(), label_for(lang).to_owned(), rel));
        }
    }
    Ok(saved)
}

fn fetch_subdl(
    api_key: &str,
    missing: &[&str],
    target: &SearchTarget<'_>,
) -> Result<Vec<(String, String, String)>> {
    if api_key.is_empty() || missing.is_empty() {
        return Ok(Vec::new());
    }
    let langs = missing
        .iter()
        .map(|l| l.to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join(",");
    let encoded_key = utf8_percent_encode(api_key, NON_ALPHANUMERIC);
    let mut url = format!(
        "{}/subtitles?api_key={encoded_key}&languages={langs}&subs_per_page=30&type=movie",
        subdl_api_base()
    );
    if let Some(id) = target.tmdb_id {
        url.push_str(&format!("&tmdb_id={id}"));
    } else if let Some(imdb) = target.imdb_id.filter(|s| !s.is_empty()) {
        url.push_str(&format!(
            "&imdb_id={}",
            utf8_percent_encode(imdb, NON_ALPHANUMERIC)
        ));
    } else {
        url.push_str(&format!(
            "&film_name={}",
            utf8_percent_encode(target.title, NON_ALPHANUMERIC)
        ));
        if let Some(y) = target.year {
            url.push_str(&format!("&year={y}"));
        }
    }
    let mut res = AGENT
        .get(&url)
        .call()
        .map_err(|e| anyhow::anyhow!("Subdl HTTP error: {e:?}"))?;
    ensure!(
        res.status().is_success(),
        "Subdl returned HTTP {}",
        res.status()
    );
    let body: Value = serde_json::from_slice(
        &res.body_mut()
            .with_config()
            .limit(4 * 1024 * 1024)
            .read_to_vec()?,
    )?;
    let mut pick_by_lang: BTreeMap<&'static str, String> = BTreeMap::new();
    for item in body["subtitles"].as_array().into_iter().flatten() {
        let Some(lang) = item["lang"]
            .as_str()
            .or_else(|| item["language"].as_str())
            .and_then(normalize_lang)
        else {
            continue;
        };
        if !missing.contains(&lang) || pick_by_lang.contains_key(lang) {
            continue;
        }
        let Some(dl_path) = item["url"].as_str() else {
            continue;
        };
        if dl_path.starts_with('/') && !dl_path.contains("..") {
            pick_by_lang.insert(lang, dl_path.to_owned());
        }
    }
    let dl_base = subdl_dl_base();
    let mut saved = Vec::new();
    for (lang, dl_path) in pick_by_lang {
        let mut dl_res = AGENT.get(&format!("{dl_base}{dl_path}")).call()?;
        if !dl_res.status().is_success() {
            continue;
        }
        let bytes = dl_res
            .body_mut()
            .with_config()
            .limit(MAX_ARCHIVE_BYTES)
            .read_to_vec()?;
        let (ext, sub_bytes) = if bytes.starts_with(&[0x50, 0x4b, 0x03, 0x04]) {
            match extract_subtitle_from_zip(&bytes) {
                Ok(pair) => pair,
                Err(_) => continue,
            }
        } else {
            ("srt".to_owned(), bytes)
        };
        let Ok(text) = subtitles::decode_bytes(&sub_bytes) else {
            continue;
        };
        let final_ext = if text.trim_start().starts_with("WEBVTT") {
            "vtt"
        } else {
            &ext
        };
        if let Ok(rel) =
            subtitles::save_fetched(target.captions_dir, target.movie_id, lang, &text, final_ext)
        {
            saved.push((lang.to_owned(), label_for(lang).to_owned(), rel));
        }
    }
    Ok(saved)
}

pub(crate) enum FetchOutcome {
    NoProviders,
    AlreadyComplete,
    Saved(Vec<(String, String)>),
    NoneFound,
}

pub(crate) fn fetch_core(app: &Pilot, id: &str) -> ApiResult<FetchOutcome> {
    if id.starts_with("personal-") {
        return Err(StatusCode::NOT_FOUND);
    }
    let (os_key, subdl_key, movie, files, fetched_langs) = {
        let db = app.database();
        let (os_key, subdl_key) = connections::subtitle_keys(&db).map_err(internal)?;
        let row: Option<(String, String)> = db
            .query_row(
                "SELECT m.metadata, f.assets FROM movies m JOIN film_assets f USING(id) WHERE m.id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(internal)?;
        let Some((meta_json, assets_json)) = row else {
            return Err(StatusCode::NOT_FOUND);
        };
        let movie: Movie = serde_json::from_str(&meta_json).map_err(internal)?;
        let files: catalog::MovieFiles = serde_json::from_str(&assets_json).map_err(internal)?;
        let mut stmt = db
            .prepare("SELECT lang FROM fetched_subtitles WHERE movie_id=?1")
            .map_err(internal)?;
        let fetched_langs: HashSet<String> = stmt
            .query_map([id], |r| r.get::<_, String>(0))
            .map_err(internal)?
            .collect::<rusqlite::Result<_>>()
            .map_err(internal)?;
        (os_key, subdl_key, movie, files, fetched_langs)
    };

    if os_key.is_empty() && subdl_key.is_empty() {
        return Ok(FetchOutcome::NoProviders);
    }

    let mut missing: Vec<&'static str> = TARGET_LANGUAGES
        .iter()
        .map(|(code, _)| *code)
        .filter(|code| !files.subtitles.contains_key(*code) && !fetched_langs.contains(*code))
        .collect();

    if missing.is_empty() {
        return Ok(FetchOutcome::AlreadyComplete);
    }

    let root = if files.series { &app.series } else { &app.film };
    let video_hash = root
        .as_ref()
        .and_then(|root| crate::importer::resolve(root, &files.video).ok())
        .and_then(|p| moviehash(&p).ok());

    let target = SearchTarget {
        movie_id: id,
        title: &movie.title,
        year: movie.year,
        tmdb_id: files.tmdb_id,
        imdb_id: files.imdb_id.as_deref(),
        hash: video_hash.as_deref(),
        episode: files.series,
        captions_dir: &app.captions,
    };

    let mut saved = Vec::new();
    match fetch_opensubtitles(&os_key, &missing, &target) {
        Ok(found) => saved.extend(found),
        Err(err) => eprintln!("OpenSubtitles fetch: {err}"),
    }

    let got: HashSet<String> = saved.iter().map(|(l, _, _)| l.clone()).collect();
    missing.retain(|code| !got.contains(*code));

    if !missing.is_empty() && !files.series {
        match fetch_subdl(&subdl_key, &missing, &target) {
            Ok(found) => saved.extend(found),
            Err(err) => eprintln!("Subdl fetch: {err}"),
        }
    }

    if saved.is_empty() {
        return Ok(FetchOutcome::NoneFound);
    }

    let db = app.database();
    for (lang, label, rel) in &saved {
        db.execute(
            "INSERT INTO fetched_subtitles(movie_id, lang, label, file) VALUES(?1,?2,?3,?4)
             ON CONFLICT(movie_id, lang) DO UPDATE SET label=excluded.label, file=excluded.file",
            params![id, lang, label, rel],
        )
        .map_err(internal)?;
    }

    Ok(FetchOutcome::Saved(
        saved
            .into_iter()
            .map(|(lang, label, _)| (lang, label))
            .collect(),
    ))
}

pub(crate) async fn fetch_for_movie(
    State(app): App,
    RoutePath(id): RoutePath<String>,
) -> ApiResult<Json<Value>> {
    tokio::task::block_in_place(|| {
        let action = match fetch_core(&app, &id)? {
            FetchOutcome::NoProviders => {
                "info:Add an OpenSubtitles or Subdl API key in Settings to fetch subtitles."
            }
            FetchOutcome::AlreadyComplete | FetchOutcome::Saved(_) => "reload:content",
            FetchOutcome::NoneFound => {
                "info:No Danish, Vietnamese, or English subtitles were found for this title."
            }
        };
        Ok(msx_action(json!({ "action": action })))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::DeflateEncoder};
    use std::io::Write;

    fn build_zip(filename: &str, payload: &[u8], deflate: bool) -> Vec<u8> {
        let (method, compressed) = if deflate {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(payload).unwrap();
            (8u16, enc.finish().unwrap())
        } else {
            (0u16, payload.to_vec())
        };
        let mut out = Vec::new();
        out.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(filename.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(filename.as_bytes());
        out.extend_from_slice(&compressed);

        let cd_offset = out.len() as u32;
        out.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(filename.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(filename.as_bytes());
        let cd_size = out.len() as u32 - cd_offset;

        out.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn extracts_stored_and_deflated_srt_from_zip() {
        let srt = b"1\n00:00:01,000 --> 00:00:02,000\nXin chao\n";
        for deflate in [false, true] {
            let archive = build_zip("movie.vi.srt", srt, deflate);
            let (ext, extracted) = extract_subtitle_from_zip(&archive).unwrap();
            assert_eq!(ext, "srt");
            assert_eq!(extracted, srt);
        }
    }

    #[test]
    fn computes_opensubtitles_moviehash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.mkv");
        let data = vec![1u8; 131_072];
        std::fs::write(&path, &data).unwrap();
        let hash = moviehash(&path).unwrap();
        assert_eq!(hash.len(), 16);
    }
}
