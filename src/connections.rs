use anyhow::{Result, ensure};
use rusqlite::{Connection, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn token_hash(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

fn validate_key(key: &str, message: &str) -> Result<()> {
    ensure!(
        key.len() <= 4096 && key.bytes().all(|b| b.is_ascii_graphic()),
        "{message}"
    );
    Ok(())
}

pub fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS server_connections (
        id INTEGER PRIMARY KEY CHECK(id=1), url TEXT NOT NULL DEFAULT '', api_key TEXT NOT NULL DEFAULT '',
        jellyfin_revision INTEGER NOT NULL DEFAULT 0, mcp_hash TEXT NOT NULL DEFAULT '',
        mcp_revision INTEGER NOT NULL DEFAULT 0,
        tmdb_api_key TEXT NOT NULL DEFAULT '', tmdb_revision INTEGER NOT NULL DEFAULT 0,
        opensubtitles_api_key TEXT NOT NULL DEFAULT '', subdl_api_key TEXT NOT NULL DEFAULT '',
        subtitles_revision INTEGER NOT NULL DEFAULT 0)",
    )?;
    for (col, ddl) in [
        ("tmdb_api_key", "TEXT NOT NULL DEFAULT ''"),
        ("tmdb_revision", "INTEGER NOT NULL DEFAULT 0"),
        ("opensubtitles_api_key", "TEXT NOT NULL DEFAULT ''"),
        ("subdl_api_key", "TEXT NOT NULL DEFAULT ''"),
        ("subtitles_revision", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('server_connections') WHERE name=?1)",
            [col],
            |r| r.get(0),
        )?;
        if !exists {
            db.execute(
                &format!("ALTER TABLE server_connections ADD COLUMN {col} {ddl}"),
                [],
            )?;
        }
    }
    let token = std::env::var("MEDIACAVE_SETTINGS_TOKEN").unwrap_or_default();
    let tmdb = std::env::var("MEDIACAVE_TMDB_API_KEY").unwrap_or_default();
    let opensubs = std::env::var("MEDIACAVE_OPENSUBTITLES_API_KEY").unwrap_or_default();
    let subdl = std::env::var("MEDIACAVE_SUBDL_API_KEY").unwrap_or_default();
    db.execute(
        "INSERT OR IGNORE INTO server_connections(id,url,api_key,mcp_hash,tmdb_api_key,opensubtitles_api_key,subdl_api_key)
         VALUES(1,'','',?,?,?,?)",
        params![
            if token.is_empty() {
                String::new()
            } else {
                token_hash(&token)
            },
            tmdb.trim(),
            opensubs.trim(),
            subdl.trim(),
        ],
    )?;
    if !token.trim().is_empty() {
        db.execute(
            "UPDATE server_connections SET mcp_hash=?1 WHERE id=1 AND mcp_hash=''",
            [token_hash(token.trim())],
        )?;
    }
    if !tmdb.trim().is_empty() {
        db.execute(
            "UPDATE server_connections SET tmdb_api_key=?1 WHERE id=1 AND tmdb_api_key=''",
            [tmdb.trim()],
        )?;
    }
    if !opensubs.trim().is_empty() {
        db.execute(
            "UPDATE server_connections SET opensubtitles_api_key=?1 WHERE id=1 AND opensubtitles_api_key=''",
            [opensubs.trim()],
        )?;
    }
    if !subdl.trim().is_empty() {
        db.execute(
            "UPDATE server_connections SET subdl_api_key=?1 WHERE id=1 AND subdl_api_key=''",
            [subdl.trim()],
        )?;
    }
    Ok(())
}

pub fn tmdb_config(db: &Connection) -> rusqlite::Result<(String, i64)> {
    db.query_row(
        "SELECT tmdb_api_key, tmdb_revision FROM server_connections WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

pub fn tmdb_revision(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT tmdb_revision FROM server_connections WHERE id=1",
        [],
        |r| r.get(0),
    )
}

pub fn subtitle_keys(db: &Connection) -> rusqlite::Result<(String, String)> {
    db.query_row(
        "SELECT opensubtitles_api_key, subdl_api_key FROM server_connections WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

pub fn status(db: &Connection) -> rusqlite::Result<Value> {
    let (tmdb_has_key, tmdb_revision, opensubtitles_has_key, subdl_has_key, subtitles_revision, mcp_enabled, mcp_revision): (bool, i64, bool, bool, i64, bool, i64) = db.query_row(
        "SELECT tmdb_api_key!='', tmdb_revision, opensubtitles_api_key!='', subdl_api_key!='', subtitles_revision, mcp_hash!='', mcp_revision
         FROM server_connections WHERE id=1",
        [],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        },
    )?;
    let (tmdb_matched, movies_total): (i64, i64) = db
        .query_row(
            "SELECT coalesce(sum(CASE WHEN json_extract(assets,'$.tmdb_id') IS NOT NULL THEN 1 ELSE 0 END), 0),
                    count(*)
             FROM film_assets WHERE json_extract(assets,'$.series') IS NULL",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap_or((0, 0));
    Ok(json!({
        "tmdb_has_key": tmdb_has_key,
        "tmdb_revision": tmdb_revision,
        "tmdb_matched": tmdb_matched,
        "movies_total": movies_total,
        "opensubtitles_has_key": opensubtitles_has_key,
        "subdl_has_key": subdl_has_key,
        "subtitles_revision": subtitles_revision,
        "mcp_enabled": mcp_enabled,
        "mcp_revision": mcp_revision,
    }))
}

pub fn mcp_authorized(db: &Connection, token: Option<&str>) -> rusqlite::Result<bool> {
    use subtle::ConstantTimeEq;
    let saved: String = db.query_row(
        "SELECT mcp_hash FROM server_connections WHERE id=1",
        [],
        |r| r.get(0),
    )?;
    Ok(token
        .filter(|s| !s.is_empty())
        .is_some_and(|t| bool::from(saved.as_bytes().ct_eq(token_hash(t).as_bytes()))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TmdbEdit {
    revision: i64,
    api_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubtitlesEdit {
    revision: i64,
    opensubtitles_api_key: Option<String>,
    subdl_api_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpEdit {
    revision: i64,
    token: String,
}

pub fn update(db: &mut Connection, method: &str, args: Value) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = status(&tx)?;
    let conflict =
        json!({"error":"Settings changed. Reload the page before saving.","conflict":true});
    if method == "save_tmdb" {
        let edit: TmdbEdit = serde_json::from_value(args)?;
        if current["tmdb_revision"] != edit.revision {
            return Ok(conflict);
        }
        let key = edit.api_key.trim();
        validate_key(key, "Enter a valid TMDB API key.")?;
        tx.execute(
            "UPDATE server_connections SET tmdb_api_key=?1, tmdb_revision=tmdb_revision+1
             WHERE id=1 AND tmdb_api_key!=?1",
            [key],
        )?;
    } else if method == "save_subtitles_providers" {
        let edit: SubtitlesEdit = serde_json::from_value(args)?;
        if current["subtitles_revision"] != edit.revision {
            return Ok(conflict);
        }
        let os_key = edit.opensubtitles_api_key.as_deref().map(str::trim);
        if let Some(k) = os_key {
            validate_key(k, "Enter a valid OpenSubtitles API key.")?;
        }
        let subdl_key = edit.subdl_api_key.as_deref().map(str::trim);
        if let Some(k) = subdl_key {
            validate_key(k, "Enter a valid Subdl API key.")?;
        }
        tx.execute(
            "UPDATE server_connections
             SET opensubtitles_api_key=coalesce(?1,opensubtitles_api_key),
                 subdl_api_key=coalesce(?2,subdl_api_key),
                 subtitles_revision=subtitles_revision+1
             WHERE id=1 AND (opensubtitles_api_key!=coalesce(?1,opensubtitles_api_key)
                             OR subdl_api_key!=coalesce(?2,subdl_api_key))",
            params![os_key, subdl_key],
        )?;
    } else {
        ensure!(method == "save_mcp_access", "Unknown settings operation.");
        let edit: McpEdit = serde_json::from_value(args)?;
        if current["mcp_revision"] != edit.revision {
            return Ok(conflict);
        }
        let token = &edit.token;
        ensure!(
            token.is_empty()
                || (token.len() >= 16
                    && token.len() <= 1024
                    && token.bytes().all(|b| b.is_ascii_graphic())),
            "Use at least 16 printable characters without spaces for the MCP token."
        );
        let hash = if token.is_empty() {
            String::new()
        } else {
            token_hash(token)
        };
        tx.execute(
            "UPDATE server_connections SET mcp_hash=?1,mcp_revision=mcp_revision+1 WHERE id=1 AND mcp_hash!=?1",
            [hash],
        )?;
    }
    let result = status(&tx)?;
    tx.commit()?;
    Ok(result)
}

pub fn trigger_tmdb_refresh(db: &mut Connection) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (key, _): (String, i64) = tmdb_config(&tx)?;
    ensure!(!key.is_empty(), "Save a TMDB API key first.");
    tx.execute(
        "DELETE FROM tmdb_cache WHERE tmdb_id IS NULL OR json_extract(payload, '$.info.original_language') IS NULL",
        [],
    )?;
    tx.execute(
        "UPDATE server_connections SET tmdb_revision=tmdb_revision+1 WHERE id=1",
        [],
    )?;
    let result = status(&tx)?;
    tx.commit()?;
    Ok(result)
}
