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
static CAPTION_DIR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:film|episode)-[0-9a-f]{32}-[0-9a-f]{32}$|^fetched-(?:film|episode)-[0-9a-f]{32}$",
    )
    .unwrap()
});
static CAPTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(da|en|vi)(-x-(sdh|forced))?\.(vtt|srt)$").unwrap());
static PREVIEW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(personal-[0-9a-f]{32})-([0-9]+-[-]?[0-9]+)-(360|3840)\.jpg$").unwrap()
});
static ART: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^tmdb-(?:poster|backdrop|profile)-[0-9a-f]{24}\.jpg$").unwrap());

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
        .prepare(
            "SELECT value->>'file' FROM film_assets,json_each(assets,'$.subtitles')
             UNION ALL
             SELECT file FROM fetched_subtitles",
        )?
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
    let mut art = HashSet::new();
    for (kind, tmdb_path) in db
        .prepare(
            "SELECT 'poster', assets->>'tmdb_poster' FROM film_assets WHERE assets->>'tmdb_poster' IS NOT NULL
             UNION ALL
             SELECT 'backdrop', assets->>'tmdb_backdrop' FROM film_assets WHERE assets->>'tmdb_backdrop' IS NOT NULL
             UNION ALL
             SELECT 'poster', substr(poster, 6) FROM shows WHERE poster LIKE 'tmdb:%'
             UNION ALL
             SELECT 'profile', j.value FROM movies m, json_each(m.metadata, '$.cast_photos') j",
        )?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .flatten()
    {
        let prefix = match kind.as_str() {
            "poster" => crate::importer::tmdb::ImageKind::Poster,
            "profile" => crate::importer::tmdb::ImageKind::Profile,
            _ => crate::importer::tmdb::ImageKind::Backdrop,
        };
        if let Some(name) = crate::importer::tmdb::cache_file(Path::new(""), prefix, &tmdb_path)
            .file_name()
            .and_then(|n| n.to_str())
        {
            art.insert(name.to_owned());
        }
    }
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
