use super::{digest, stem};
use regex::Regex;
use roxmltree::{Document, Node};
use serde_json::{Value, json};
use std::{fs, path::Path, sync::LazyLock};

static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.+?)\s*\(([0-9]{4})\)$").unwrap());
static EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[^a-z0-9])s([0-9]{1,3})e([0-9]{1,4})(?:[^0-9]|$)").unwrap()
});
static PART: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b([0-9]+)of[0-9]+\b").unwrap());
static SEASON: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^season[ ._-]*([0-9]+)$").unwrap());
pub fn nfo(path: &Path) -> Option<String> {
    let m = path.symlink_metadata().ok()?;
    if !m.is_file() || m.len() > 2_000_000 {
        return None;
    }
    let data = fs::read(path).ok()?;
    let encoding = encoding_rs::Encoding::for_bom(&data)
        .map(|e| e.0)
        .or_else(|| {
            let prefix = std::str::from_utf8(
                &data[..data.iter().take(160).position(|b| *b == b'>').unwrap_or(0)],
            )
            .ok()?;
            if !prefix.starts_with("<?xml") {
                return None;
            }
            let rest = prefix
                .split_once("encoding")?
                .1
                .trim_start()
                .strip_prefix('=')?
                .trim_start();
            let label = rest.get(1..)?.split(['\'', '"']).next()?;
            encoding_rs::Encoding::for_label(label.as_bytes())
        })
        .unwrap_or(encoding_rs::UTF_8);
    let (value, _, invalid) = encoding.decode(&data);
    (!invalid).then(|| value.into_owned())
}
fn text<'a>(node: Node<'a, 'a>, tag: &str) -> Option<&'a str> {
    node.children()
        .find(|n| n.has_tag_name(tag))?
        .text()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}
fn number(n: Node, tag: &str) -> Option<u64> {
    let v = text(n, tag)?;
    if v.len() > 4 || !v.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    v.parse().ok()
}
pub fn metadata(path: &Path, doc: Option<&Document>, id: &str, fallback: Option<&Value>) -> Value {
    let title = stem(path);
    let mut v = json!({"id":id,"title":title});
    if let Some(m) = YEAR.captures(&title) {
        v["title"] = json!(m[1].trim());
        v["year"] = json!(m[2].parse::<u32>().unwrap());
    }
    if let Some(fields) = fallback.and_then(Value::as_object) {
        for (k, f) in fields {
            v[k] = f.clone();
        }
    }
    if let Some(doc) = doc {
        let node = doc.root_element();
        for (key, tag) in [
            ("title", "title"),
            ("director", "director"),
            ("overview", "plot"),
        ] {
            if let Some(t) = text(node, tag) {
                v[key] = json!(t);
            }
        }
        for (key, tag) in [("year", "year"), ("runtime_minutes", "runtime")] {
            if let Some(n) = number(node, tag) {
                v[key] = json!(n);
            }
        }
        let genres: Vec<_> = node
            .children()
            .filter(|n| n.has_tag_name("genre"))
            .filter_map(|n| n.text())
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .collect();
        let cast: Vec<_> = node
            .children()
            .filter(|n| n.has_tag_name("actor"))
            .flat_map(|n| n.children().filter(|c| c.has_tag_name("name")))
            .filter_map(|n| n.text())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !genres.is_empty() || v.get("genres").is_none() {
            v["genres"] = json!(genres);
        }
        if !cast.is_empty() || v.get("cast").is_none() {
            v["cast"] = json!(cast);
        }
    }
    v
}
pub fn episode(relative: &Path, doc: Option<&Document>) -> Option<Value> {
    let mut parts = relative.iter();
    let show = parts.next()?.to_str()?;
    parts.next()?;
    let title = stem(relative);
    let m = EPISODE.captures(&title);
    let folder = relative.parent()?.file_name()?.to_str()?;
    let mut season = m
        .as_ref()
        .and_then(|c| c[1].parse().ok())
        .or_else(|| SEASON.captures(folder)?.get(1)?.as_str().parse().ok())
        .unwrap_or(1u64);
    let mut episode = m
        .and_then(|c| c[2].parse().ok())
        .or_else(|| PART.captures(&title)?[1].parse().ok());
    let mut show_title = show;
    if let Some(n) = doc
        .map(|d| d.root_element())
        .filter(|n| n.has_tag_name("episodedetails"))
    {
        show_title = text(n, "showtitle").unwrap_or(show);
        season = number(n, "season").unwrap_or(season);
        episode = number(n, "episode").or(episode);
    }
    Some(
        json!({"show_id":&digest(show)[..24],"show":show_title,"season":season,"episode":episode?}),
    )
}
