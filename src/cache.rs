use crate::catalog::Library;
use anyhow::Result;
use regex::Regex;
use rusqlite::Connection;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
    thread,
    time::Duration,
};

const GRACE: Duration = Duration::from_secs(24 * 60 * 60);
static CAPTION_DIR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(film|episode)-[0-9a-f]{32}-[0-9a-f]{32}$").unwrap());
static CAPTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(da|en|vi)(-x-(sdh|forced))?\.(vtt|srt)$").unwrap());
static PREVIEW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(personal-[0-9a-f]{32})-([0-9]+-[-]?[0-9]+)-(360|3840)\.jpg$").unwrap()
});
static ART: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:library-[0-9a-f]{64}\.json|[0-9a-fA-F-]{32,36}-[0-9a-f]{24}(?:-backdrop)?\.jpg)$",
    )
    .unwrap()
});

fn visit(dir: &Path, mut f: impl FnMut(fs::DirEntry, &str) -> Result<()>) -> Result<()> {
    match dir.symlink_metadata() {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(name) = name.to_str() {
            f(entry, name)?;
        }
    }
    Ok(())
}
fn old(file: &fs::DirEntry) -> bool {
    file.metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age >= GRACE)
}
fn empty(dir: &Path) -> Result<()> {
    if fs::read_dir(dir)?.next().is_none() {
        fs::remove_dir(dir)?;
    }
    Ok(())
}
fn collect(path: &Path, thumbs: &HashSet<PathBuf>) -> Result<()> {
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(5))?;
    let live = db
        .prepare("SELECT value->>'file' FROM film_assets,json_each(assets,'$.subtitles')")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter_map(|f| f.split_once('/').map(|(dir, _)| dir.to_owned()))
        .collect::<HashSet<_>>();
    visit(&path.with_extension("subtitles"), |dir, name| {
        if dir.file_type()?.is_dir()
            && CAPTION_DIR.is_match(name)
            && old(&dir)
            && !live.contains(name)
        {
            visit(&dir.path(), |f, n| {
                if f.file_type()?.is_file() && CAPTION.is_match(n) {
                    fs::remove_file(f.path())?;
                }
                Ok(())
            })?;
            empty(&dir.path())?;
        }
        Ok(())
    })?;
    let mut preview = db.prepare("SELECT EXISTS(SELECT 1 FROM personal WHERE id=? AND stamp=?)")?;
    visit(&path.with_extension("previews"), |f, n| {
        if f.file_type()?.is_file()
            && old(&f)
            && let Some(m) = PREVIEW.captures(n)
            && !preview.query_row([&m[1], &m[2]], |r| r.get::<_, bool>(0))?
        {
            fs::remove_file(f.path())?;
        }
        Ok(())
    })?;
    let mut art = db
        .prepare(
            "SELECT (assets->>'jellyfin_id')||'-'||(assets->>'jellyfin_tag')||'.jpg'
         FROM film_assets WHERE assets->>'jellyfin_id' IS NOT NULL AND assets->>'jellyfin_tag' IS NOT NULL
         UNION ALL
         SELECT (assets->>'jellyfin_id')||'-'||(assets->>'jellyfin_backdrop_tag')||'-backdrop.jpg'
         FROM film_assets WHERE assets->>'jellyfin_id' IS NOT NULL AND assets->>'jellyfin_backdrop_tag' IS NOT NULL",
        )?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    let (url, key): (String, String) = db.query_row(
        "SELECT url,api_key FROM server_connections WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    art.insert(crate::importer::jellyfin::index_name(&url, &key));
    visit(&path.with_extension("artwork"), |f, n| {
        if f.file_type()?.is_file() && old(&f) && ART.is_match(n) && !art.contains(n) {
            fs::remove_file(f.path())?;
        }
        Ok(())
    })?;
    visit(&path.with_extension("thumbs"), |dir, _| {
        if dir.file_type()?.is_dir() {
            visit(&dir.path(), |f, n| {
                if f.file_type()?.is_file()
                    && n.strip_suffix(".jpg")
                        .is_some_and(|s| s.parse::<usize>().is_ok())
                    && old(&f)
                    && !thumbs.contains(&f.path())
                {
                    fs::remove_file(f.path())?;
                }
                Ok(())
            })?;
            if old(&dir) {
                empty(&dir.path())?;
            }
        }
        Ok(())
    })
}
pub fn start(path: &Path, library: &Library) -> Result<()> {
    let path = path.to_owned();
    let thumbs = library
        .albums
        .values()
        .flat_map(|album| album.photos.iter().map(|p| p.thumbnail.clone()))
        .collect();
    thread::Builder::new()
        .name("cache-cleanup".into())
        .spawn(move || {
            loop {
                if let Err(e) = collect(&path, &thumbs) {
                    eprintln!("Media cache cleanup: {e}");
                }
                thread::sleep(Duration::from_secs(6 * 3600));
            }
        })?;
    Ok(())
}
