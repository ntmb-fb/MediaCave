use super::digest;
use anyhow::{Context, Result, ensure};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, LazyLock};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::Path,
    time::Duration,
};

#[derive(Clone)]
pub struct ConnectionInfo {
    pub revision: i64,
    url: String,
    key: String,
}
pub fn connection(db: &rusqlite::Connection) -> rusqlite::Result<ConnectionInfo> {
    db.query_row(
        "SELECT url,api_key,jellyfin_revision FROM server_connections WHERE id=1",
        [],
        |r| {
            Ok(ConnectionInfo {
                url: r.get(0)?,
                key: r.get(1)?,
                revision: r.get(2)?,
            })
        },
    )
}
pub fn revision(db: &rusqlite::Connection) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT jellyfin_revision FROM server_connections WHERE id=1",
        [],
        |r| r.get(0),
    )
}
static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into()
});

struct Client {
    url: String,
    key: String,
}
impl Client {
    fn new(info: ConnectionInfo) -> Result<Option<Self>> {
        let ConnectionInfo { url, key, .. } = info;
        if url.is_empty() || key.is_empty() {
            return Ok(None);
        }
        crate::connections::validate_url(&url)?;
        Ok(Some(Self { url, key }))
    }
    fn get(&self, path: &str, limit: u64) -> Result<Vec<u8>> {
        let key = utf8_percent_encode(&self.key, NON_ALPHANUMERIC);
        let mut response = AGENT
            .get(format!("{}{path}", self.url))
            .header("Authorization", format!(r#"MediaBrowser Token="{key}""#))
            .call()?;
        ensure!(response.status().is_success(), "Jellyfin request failed");
        Ok(response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()?)
    }
    fn movies(&self) -> Result<Vec<Movie>> {
        let mut movies = Vec::new();
        let mut offset = 0;
        loop {
            let path = format!(
                "/Items?Recursive=true&IncludeItemTypes=Movie&Fields=Path,Genres,Overview,People,MediaSources&EnableUserData=false&EnableTotalRecordCount=true&EnableImageTypes=Primary,Backdrop&StartIndex={offset}&Limit=100&SortBy=SortName"
            );
            let page: Value = serde_json::from_slice(&self.get(&path, 16 * 1024 * 1024)?)?;
            let items = page["Items"].as_array().context("Missing Jellyfin items")?;
            for item in items {
                let mut paths = BTreeSet::new();
                for src in std::iter::once(item)
                    .chain(item["MediaSources"].as_array().into_iter().flatten())
                {
                    if let Some(p) = src["Path"].as_str().filter(|p| !p.is_empty()) {
                        paths.insert(p.to_owned());
                    }
                }
                if paths.is_empty() {
                    continue;
                }
                let people = |kind: &str| {
                    item["People"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|p| p["Type"] == kind)
                        .filter_map(|p| p["Name"].as_str())
                        .filter(|n| !n.is_empty())
                        .collect::<Vec<_>>()
                };
                let mut info = json!({});
                for (key, field) in [
                    ("title", "Name"),
                    ("overview", "Overview"),
                    ("year", "ProductionYear"),
                    ("genres", "Genres"),
                ] {
                    let v = &item[field];
                    if !v.is_null()
                        && v != ""
                        && v != 0
                        && v.as_array().is_none_or(|v| !v.is_empty())
                    {
                        info[key] = v.clone();
                    }
                }
                let runtime = (item["RunTimeTicks"].as_f64().unwrap_or_default() / 600_000_000.)
                    .round_ties_even() as u64;
                if runtime > 0 {
                    info["runtime_minutes"] = json!(runtime);
                }
                let directors = people("Director");
                if !directors.is_empty() {
                    info["director"] = json!(directors.join(", "));
                }
                let cast = people("Actor");
                if !cast.is_empty() {
                    info["cast"] = json!(cast);
                }
                movies.push(Movie {
                    paths,
                    info,
                    id: item["Id"].as_str().context("Missing Jellyfin ID")?.into(),
                    tag: item["ImageTags"]["Primary"].as_str().map(str::to_owned),
                    backdrop_tag: item["BackdropImageTags"][0].as_str().map(str::to_owned),
                });
            }
            offset += items.len();
            if offset
                >= page["TotalRecordCount"]
                    .as_u64()
                    .context("Missing Jellyfin count")? as usize
            {
                return Ok(movies);
            }
            ensure!(!items.is_empty(), "Incomplete Jellyfin page");
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Movie {
    paths: BTreeSet<String>,
    pub info: Value,
    pub id: String,
    pub tag: Option<String>,
    pub backdrop_tag: Option<String>,
}

pub fn index_name(url: &str, key: &str) -> String {
    format!("library-{}.json", digest(format!("{url}\0{key}")))
}
pub fn cache_mtime(cache: &Path, info: &ConnectionInfo) -> Option<i128> {
    if info.url.is_empty() || info.key.is_empty() {
        return None;
    }
    let m = fs::metadata(cache.join(index_name(&info.url, &info.key))).ok()?;
    Some(super::mtime(&m))
}
pub fn needs_refresh(cache: &Path, info: &ConnectionInfo) -> bool {
    if info.url.is_empty() || info.key.is_empty() {
        return false;
    }
    let file = cache.join(index_name(&info.url, &info.key));
    fs::metadata(&file)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_none_or(|age| age > Duration::from_secs(3600))
}
pub fn library(cache: &Path, info: ConnectionInfo) -> Result<HashMap<String, Option<Arc<Movie>>>> {
    let Some(client) = Client::new(info)? else {
        return Ok(HashMap::new());
    };
    fs::create_dir_all(cache)?;
    let file = cache.join(index_name(&client.url, &client.key));
    if fs::metadata(&file)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_none_or(|age| age > Duration::from_secs(3600))
    {
        match client.movies() {
            Ok(movies) => {
                let mut temp = tempfile::NamedTempFile::new_in(cache)?;
                serde_json::to_writer(&mut temp, &movies)?;
                temp.persist(&file)?;
            }
            Err(e) => eprintln!("Jellyfin catalog unavailable: {e}"),
        }
    }
    let mut matches = HashMap::new();
    if file.is_file() {
        let movies: Vec<Movie> =
            match serde_json::from_reader(std::io::BufReader::new(fs::File::open(&file)?)) {
                Ok(movies) => movies,
                Err(error) => {
                    eprintln!("Corrupt Jellyfin catalog cache: {error}");
                    let _ = fs::remove_file(&file);
                    return Ok(HashMap::new());
                }
            };
        for movie in movies {
            let movie = Arc::new(movie);
            for path in &movie.paths {
                let normalized = path.replace('\\', "/");
                let mut suffix = normalized.trim_matches('/');
                loop {
                    matches
                        .entry(suffix.to_owned())
                        .and_modify(|v: &mut Option<Arc<Movie>>| {
                            if v.as_ref().is_some_and(|m| m.id != movie.id) {
                                *v = None;
                            }
                        })
                        .or_insert_with(|| Some(movie.clone()));
                    if let Some((_, tail)) = suffix.split_once('/') {
                        suffix = tail;
                    } else {
                        break;
                    }
                }
            }
        }
    }
    Ok(matches)
}

pub fn valid_id(id: &str) -> bool {
    (32..=36).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}
#[derive(Clone, Copy)]
pub(crate) enum ImageKind {
    Poster,
    Backdrop,
}

pub(crate) fn image(info: ConnectionInfo, id: &str, kind: ImageKind, dest: &Path) -> Result<()> {
    ensure!(valid_id(id), "Invalid Jellyfin image ID");
    let client = Client::new(info)?.context("Jellyfin is unavailable")?;
    let (image_path, width) = match kind {
        ImageKind::Poster => ("Primary", 480),
        ImageKind::Backdrop => ("Backdrop/0", 1280),
    };
    let bytes = client.get(
        &format!("/Items/{id}/Images/{image_path}?format=Jpg&maxWidth={width}"),
        5 * 1024 * 1024,
    )?;
    ensure!(bytes.starts_with(&[255, 216, 255]), "Invalid JPEG");
    fs::write(dest, bytes)?;
    Ok(())
}
