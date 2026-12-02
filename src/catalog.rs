use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    movies: Vec<MovieInput>,
    #[serde(default)]
    albums: Vec<AlbumInput>,
}

#[derive(Deserialize)]
struct MovieInput {
    file: PathBuf,
    poster: Option<PathBuf>,
    backdrop: Option<PathBuf>,
    #[serde(default)]
    subtitles: Vec<SubtitleInput>,
    #[serde(flatten)]
    movie: Movie,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubtitleInput {
    language: String,
    label: String,
    file: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AlbumInput {
    id: String,
    title: String,
    directory: PathBuf,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Movie {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_language: Option<String>,
    pub year: Option<u16>,
    pub runtime_minutes: Option<u32>,
    pub overview: Option<String>,
    pub director: Option<String>,
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default)]
    pub cast: Vec<String>,
    /// TMDB profile image path for each cast name, such as `/abc.jpg`.
    /// The TV details API sends it. MCP answers leave it out to stay small.
    #[serde(default, skip_serializing)]
    pub cast_photos: BTreeMap<String, String>,
}

impl Movie {
    /// Returns true if one cast name contains all words of `name`.
    /// The match ignores case and accents, so "penelope cruz" finds "Penélope Cruz".
    pub fn has_actor(&self, name: &str) -> bool {
        let words: Vec<String> = fold(name).split_whitespace().map(str::to_owned).collect();
        !words.is_empty()
            && self.cast.iter().any(|actor| {
                let actor = fold(actor);
                words.iter().all(|word| actor.contains(word.as_str()))
            })
    }
}

/// Lowercases `text` and removes the accents from Latin letters.
pub fn fold(text: &str) -> String {
    const TABLE: &[(char, &str)] = &[
        ('a', "àáâãäåāăąạảấầẩẫậắằẳẵặ"),
        ('c', "çćč"),
        ('d', "ďđ"),
        ('e', "èéêëēęěẹẻẽếềểễệ"),
        ('i', "ìíîïīįỉị"),
        ('l', "ł"),
        ('n', "ñńň"),
        ('o', "òóôõöøōőơọỏốồổỗộớờởỡợ"),
        ('r', "ř"),
        ('s', "śšş"),
        ('t', "ť"),
        ('u', "ùúûüūůűưụủứừửữự"),
        ('y', "ýÿỳỵỷỹ"),
        ('z', "źżž"),
    ];
    text.to_lowercase()
        .chars()
        .map(|c| {
            TABLE
                .iter()
                .find(|(_, accented)| accented.contains(c))
                .map_or(c, |(base, _)| *base)
        })
        .collect()
}

#[derive(Clone, Default, Deserialize)]
pub struct MovieFiles {
    #[serde(default)]
    pub series: bool,
    pub tmdb_id: Option<u64>,
    pub imdb_id: Option<String>,
    pub tmdb_poster: Option<String>,
    pub tmdb_backdrop: Option<String>,
    #[serde(default)]
    pub sidecars: BTreeMap<String, Subtitle>,
    pub video: PathBuf,
    pub poster: Option<PathBuf>,
    pub backdrop: Option<PathBuf>,
    pub subtitles: BTreeMap<String, Subtitle>,
}

#[derive(Clone, Deserialize)]
pub struct Subtitle {
    pub label: String,
    pub file: PathBuf,
}

pub struct Photo {
    pub title: String,
    pub image: PathBuf,
    pub thumbnail: PathBuf,
}

pub struct Album {
    pub title: String,
    pub photos: Vec<Photo>,
}

#[derive(Default)]
pub struct Library {
    pub movies: BTreeMap<String, MovieFiles>,
    pub albums: BTreeMap<String, Album>,
}

#[derive(Default, Serialize)]
pub struct Playback {
    pub position_seconds: f64,
    pub watched: bool,
    #[serde(skip_serializing)]
    pub duration_seconds: Option<f64>,
}

#[derive(Serialize)]
pub struct CatalogEntry {
    #[serde(flatten)]
    pub movie: Movie,
    pub playback: Playback,
}

pub struct MovieSummary {
    pub id: String,
    pub title: String,
    pub year: Option<u16>,
    pub playback: Playback,
}

impl Library {
    pub fn load(root: &Path, manifest_path: &Path, db_path: &Path) -> Result<(Self, Vec<Movie>)> {
        if root == Path::new("/media")
            && manifest_path == Path::new("/config/pilot.json")
            && (!root.try_exists()? || !manifest_path.try_exists()?)
        {
            return Ok((Self::default(), Vec::new()));
        }
        let root = root.canonicalize().context("Open the media directory")?;
        let manifest: Manifest = serde_json::from_slice(&fs::read(manifest_path)?)
            .with_context(|| format!("Read catalog {}", manifest_path.display()))?;
        let mut movies = BTreeMap::new();
        let mut metadata = Vec::new();

        for item in manifest.movies {
            let id = &item.movie.id;
            ensure!(
                valid_id(id) && !movies.contains_key(id),
                "Invalid or duplicate movie ID: {id}"
            );
            ensure!(
                !item.movie.title.trim().is_empty(),
                "Movie {id} needs a title"
            );
            let video = media_path(&root, &item.file)?;
            ensure!(
                video.is_file()
                    && matches!(extension(&video).as_str(), "mkv" | "mp4" | "m4v" | "webm"),
                "Unsupported movie file: {}",
                video.display()
            );
            let poster = item
                .poster
                .map(|path| media_path(&root, &path))
                .transpose()?;
            if let Some(path) = &poster {
                ensure!(
                    path.is_file() && is_photo(path),
                    "Unsupported poster: {}",
                    path.display()
                );
            }
            let backdrop = item
                .backdrop
                .map(|path| media_path(&root, &path))
                .transpose()?;
            if let Some(path) = &backdrop {
                ensure!(
                    path.is_file() && is_photo(path),
                    "Unsupported backdrop: {}",
                    path.display()
                );
            }
            let mut subtitles = BTreeMap::new();
            for track in item.subtitles {
                ensure!(
                    valid_id(&track.language) && !subtitles.contains_key(&track.language),
                    "Invalid or duplicate subtitle language for movie {id}: {}",
                    track.language
                );
                ensure!(
                    !track.label.trim().is_empty() && !track.label.contains(':'),
                    "Subtitle labels cannot be empty or contain a colon (movie {id})"
                );
                let file = media_path(&root, &track.file)?;
                ensure!(
                    file.is_file() && matches!(extension(&file).as_str(), "srt" | "vtt"),
                    "Use an SRT or WebVTT file for movie {id}: {}",
                    file.display()
                );
                subtitles.insert(
                    track.language,
                    Subtitle {
                        label: track.label,
                        file,
                    },
                );
            }
            movies.insert(
                id.clone(),
                MovieFiles {
                    series: false,
                    tmdb_id: None,
                    imdb_id: None,
                    tmdb_poster: None,
                    tmdb_backdrop: None,
                    sidecars: BTreeMap::new(),
                    video,
                    poster,
                    backdrop,
                    subtitles,
                },
            );
            metadata.push(item.movie);
        }
        ensure!(
            !movies.is_empty(),
            "Add at least one movie to the pilot catalog"
        );

        let mut albums = BTreeMap::new();
        let thumbs_root = db_path.with_extension("thumbs");
        for item in manifest.albums {
            ensure!(
                valid_id(&item.id) && !albums.contains_key(&item.id),
                "Invalid or duplicate album ID: {}",
                item.id
            );
            let directory = media_path(&root, &item.directory)?;
            let mut paths = fs::read_dir(&directory)?
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<std::io::Result<Vec<_>>>()?;
            paths.sort();
            let thumbs = thumbs_root.join(&item.id);
            fs::create_dir_all(&thumbs)?;
            let mut photos = Vec::new();
            for path in paths
                .into_iter()
                .filter(|path| path.is_file() && is_photo(path))
            {
                let image = path.canonicalize()?;
                ensure!(
                    image.starts_with(&root),
                    "Photo is outside the media directory: {}",
                    path.display()
                );
                let thumbnail = thumbs.join(format!("{}.jpg", photos.len()));
                image::open(&image)
                    .with_context(|| format!("Decode photo {}", image.display()))?
                    .thumbnail(480, 270)
                    .into_rgb8()
                    .save(&thumbnail)?;
                photos.push(Photo {
                    title: path
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    image,
                    thumbnail,
                });
            }
            ensure!(
                !photos.is_empty(),
                "No JPEG or PNG photos in {}",
                directory.display()
            );
            albums.insert(
                item.id,
                Album {
                    title: item.title,
                    photos,
                },
            );
        }

        Ok((Self { movies, albums }, metadata))
    }
}

pub fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}

fn is_photo(path: &Path) -> bool {
    matches!(extension(path).as_str(), "jpg" | "jpeg" | "png")
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn media_path(root: &Path, path: &Path) -> Result<PathBuf> {
    ensure!(
        !path.is_absolute(),
        "Media path must be relative: {}",
        path.display()
    );
    let resolved = root
        .join(path)
        .canonicalize()
        .with_context(|| format!("Open media path {}", path.display()))?;
    ensure!(
        resolved.starts_with(root),
        "Media path is outside the media directory: {}",
        path.display()
    );
    Ok(resolved)
}

pub fn open_pilot(
    path: &Path,
    profile: &str,
    movies: &[Movie],
    library: &Library,
    film: bool,
    series: bool,
) -> Result<Connection> {
    ensure!(
        valid_id(profile),
        "Use letters, digits, hyphens, or underscores in the profile name"
    );
    let mut db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA cache_size = -2048;
         PRAGMA wal_autocheckpoint = 1000;
         CREATE TABLE IF NOT EXISTS movies (id TEXT PRIMARY KEY, metadata TEXT NOT NULL);
         CREATE INDEX IF NOT EXISTS movies_series_show ON movies(json_extract(metadata, '$.series.show_id'));
         CREATE TABLE IF NOT EXISTS movie_added (id TEXT PRIMARY KEY, added_at INTEGER NOT NULL);
         CREATE INDEX IF NOT EXISTS movie_added_at ON movie_added(added_at DESC);
         CREATE TABLE IF NOT EXISTS shows (id TEXT PRIMARY KEY, metadata TEXT NOT NULL, poster TEXT);
         CREATE TABLE IF NOT EXISTS film_assets (id TEXT PRIMARY KEY, assets TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS folder_settings (source TEXT PRIMARY KEY, revision INTEGER NOT NULL, policy TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS personal (id TEXT PRIMARY KEY,source TEXT NOT NULL,parent TEXT NOT NULL,path TEXT NOT NULL,
             title TEXT NOT NULL,kind TEXT NOT NULL,stamp TEXT NOT NULL);
         CREATE INDEX IF NOT EXISTS personal_source ON personal(source);
         CREATE INDEX IF NOT EXISTS personal_parent ON personal(parent);
         CREATE INDEX IF NOT EXISTS personal_parent_kind ON personal(parent, kind);
         CREATE TABLE IF NOT EXISTS profiles (name TEXT PRIMARY KEY);
         CREATE TABLE IF NOT EXISTS playback (
             profile TEXT NOT NULL,
             movie TEXT NOT NULL,
             position REAL NOT NULL DEFAULT 0,
             duration REAL,
             watched INTEGER NOT NULL DEFAULT 0,
             session TEXT NOT NULL,
             PRIMARY KEY (profile, movie)
         );
         CREATE TABLE IF NOT EXISTS tmdb_cache (
             cache_key TEXT PRIMARY KEY,
             kind TEXT NOT NULL,
             tmdb_id INTEGER,
             payload TEXT,
             fetched_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS tmdb_overrides (
             item_id TEXT PRIMARY KEY,
             kind TEXT NOT NULL,
             tmdb_id INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS fetched_subtitles (
             movie_id TEXT NOT NULL,
             lang TEXT NOT NULL,
             label TEXT NOT NULL,
             file TEXT NOT NULL,
             PRIMARY KEY (movie_id, lang)
         );",
    )?;
    let transaction = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let has_last_played: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('playback') WHERE name='last_played')",
        [],
        |row| row.get(0),
    )?;
    if !has_last_played {
        transaction.execute(
            "ALTER TABLE playback ADD COLUMN last_played INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    transaction.execute(
        "CREATE INDEX IF NOT EXISTS playback_continue ON playback(profile, watched, last_played DESC)",
        [],
    )?;
    transaction.execute("INSERT OR IGNORE INTO profiles VALUES (?1)", [profile])?;
    for (id, files) in &library.movies {
        let needs_date: bool = transaction.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM movie_added WHERE id=?1)",
            [id],
            |r| r.get(0),
        )?;
        if needs_date {
            let modified = std::os::unix::fs::MetadataExt::mtime(&fs::metadata(&files.video)?);
            transaction.execute(
                "INSERT INTO movie_added(id,added_at) SELECT ?1,
                 CASE WHEN EXISTS(SELECT 1 FROM movies WHERE id=?1) THEN ?2 ELSE unixepoch() END",
                params![id, modified],
            )?;
        }
    }
    transaction.execute("DELETE FROM film_assets WHERE CASE WHEN json_extract(assets,'$.series') THEN NOT ?2 ELSE NOT ?1 END",params![film,series])?;
    transaction.execute("DELETE FROM movies WHERE NOT EXISTS(SELECT 1 FROM film_assets WHERE film_assets.id=movies.id)",[])?;
    if !series {
        transaction.execute("DELETE FROM shows", [])?;
    }
    for movie in movies {
        transaction.execute(
            "INSERT INTO movies (id, metadata) VALUES (?1, ?2)",
            params![movie.id, serde_json::to_string(movie)?],
        )?;
    }
    transaction.commit()?;
    Ok(db)
}

pub fn open_readonly(path: &Path, profile: &str) -> Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("Open pilot database {} for reading", path.display()))?;
    db.busy_timeout(Duration::from_secs(2))?;
    let known: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM profiles WHERE name = ?1)",
        [profile],
        |row| row.get(0),
    )?;
    ensure!(known, "Unknown pilot profile: {profile}");
    Ok(db)
}

pub fn entries(
    db: &Connection,
    profile: &str,
    movie_id: Option<&str>,
) -> Result<Vec<CatalogEntry>> {
    let mut statement = db.prepare(
        "SELECT m.metadata, COALESCE(p.position, 0), COALESCE(p.watched, 0), p.duration
         FROM movies m LEFT JOIN playback p ON m.id = p.movie AND p.profile = ?1
         WHERE ((?2 IS NULL AND json_extract(m.metadata, '$.series') IS NULL) OR m.id = ?2)",
    )?;
    let rows = statement.query_map(params![profile, movie_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            Playback {
                position_seconds: row.get(1)?,
                watched: row.get(2)?,
                duration_seconds: row.get(3)?,
            },
        ))
    })?;
    let mut result = Vec::new();
    for row in rows {
        let (metadata, playback) = row?;
        result.push(CatalogEntry {
            movie: serde_json::from_str(&metadata)?,
            playback,
        });
    }
    result.sort_by_cached_key(|entry| (entry.movie.title.to_lowercase(), entry.movie.id.clone()));
    Ok(result)
}

pub fn movie_summaries(db: &Connection, profile: &str) -> Result<Vec<MovieSummary>> {
    let mut statement = db.prepare(
        "SELECT m.id, COALESCE(m.metadata->>'title', m.id), json_extract(m.metadata, '$.year'),
                COALESCE(p.position, 0), COALESCE(p.watched, 0), p.duration
         FROM movies m LEFT JOIN playback p ON m.id = p.movie AND p.profile = ?1
         WHERE json_extract(m.metadata, '$.series') IS NULL",
    )?;
    let rows = statement.query_map([profile], |row| {
        Ok(MovieSummary {
            id: row.get(0)?,
            title: row.get(1)?,
            year: row
                .get::<_, Option<i64>>(2)?
                .and_then(|y| u16::try_from(y).ok()),
            playback: Playback {
                position_seconds: row.get(3)?,
                watched: row.get(4)?,
                duration_seconds: row.get(5)?,
            },
        })
    })?;
    let mut result = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    result.sort_by_cached_key(|entry| (entry.title.to_lowercase(), entry.id.clone()));
    Ok(result)
}

pub fn begin_playback(db: &mut Connection, profile: &str, id: &str, session: &str) -> Result<f64> {
    let transaction = db.transaction()?;
    transaction.execute(
        "INSERT INTO playback (profile, movie, session) VALUES (?1, ?2, ?3)
         ON CONFLICT (profile, movie) DO UPDATE SET session = excluded.session",
        params![profile, id, session],
    )?;
    let position = transaction.query_row(
        "SELECT position FROM playback WHERE profile = ?1 AND movie = ?2",
        params![profile, id],
        |row| row.get(0),
    )?;
    transaction.commit()?;
    Ok(position)
}

pub fn save_playback(
    db: &Connection,
    profile: &str,
    id: &str,
    session: &str,
    position: f64,
    duration: Option<f64>,
    ended: bool,
) -> Result<bool> {
    let updated = db.execute(
        "UPDATE playback
         SET position = CASE WHEN ?6 THEN 0 WHEN ?4 > 0 THEN ?4 ELSE position END,
             duration = COALESCE(?5, duration),
             watched = watched OR ?6,
             last_played = CASE WHEN ?4 > 0 OR ?6 THEN cast(unixepoch('subsec') * 1000 AS INTEGER) ELSE last_played END,
             session = CASE WHEN ?6 THEN '' ELSE session END
         WHERE profile = ?1 AND movie = ?2 AND session = ?3",
        params![profile, id, session, position, duration, ended],
    )?;
    Ok(updated > 0)
}
