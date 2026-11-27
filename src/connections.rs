use anyhow::{Result, ensure};
use rusqlite::{Connection, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn token_hash(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

pub fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS server_connections (
        id INTEGER PRIMARY KEY CHECK(id=1), url TEXT NOT NULL, api_key TEXT NOT NULL,
        jellyfin_revision INTEGER NOT NULL DEFAULT 0, mcp_hash TEXT NOT NULL,
        mcp_revision INTEGER NOT NULL DEFAULT 0)",
    )?;
    let token = std::env::var("MEDIACAVE_SETTINGS_TOKEN").unwrap_or_default();
    db.execute(
        "INSERT OR IGNORE INTO server_connections(id,url,api_key,mcp_hash) VALUES(1,?,?,?)",
        params![
            std::env::var("MEDIACAVE_JELLYFIN_URL")
                .unwrap_or_default()
                .trim_end_matches('/'),
            std::env::var("MEDIACAVE_JELLYFIN_API_KEY").unwrap_or_default(),
            if token.is_empty() {
                String::new()
            } else {
                token_hash(&token)
            }
        ],
    )?;
    Ok(())
}

pub fn status(db: &Connection) -> rusqlite::Result<Value> {
    db.query_row("SELECT url,api_key!='',jellyfin_revision,mcp_hash!='',mcp_revision FROM server_connections WHERE id=1",[],|row|{
        Ok(json!({"url":row.get::<_,String>(0)?,"has_key":row.get::<_,bool>(1)?,"revision":row.get::<_,i64>(2)?,
                  "mcp_enabled":row.get::<_,bool>(3)?,"mcp_revision":row.get::<_,i64>(4)?}))
    })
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

pub fn validate_url(url: &str) -> Result<()> {
    let uri = url.parse::<axum::http::Uri>().ok();
    ensure!(
        uri.as_ref()
            .is_some_and(|u| matches!(u.scheme_str(), Some("http" | "https"))
                && u.authority()
                    .is_some_and(|a| !a.host().is_empty() && !a.as_str().contains('@'))
                && u.query().is_none())
            && !url.contains(['#', '\\']),
        "Enter an HTTP or HTTPS server URL without credentials, a query or a fragment."
    );
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JellyfinEdit {
    revision: i64,
    url: String,
    api_key: Option<String>,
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
    if method == "save_jellyfin" {
        let edit: JellyfinEdit = serde_json::from_value(args)?;
        if current["revision"] != edit.revision {
            return Ok(conflict);
        }
        let url = edit.url.trim().trim_end_matches('/');
        if !url.is_empty() {
            validate_url(url)?;
        }
        let key = edit
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        ensure!(
            key.is_none_or(|s| s.len() <= 4096 && s.bytes().all(|b| b.is_ascii_graphic())),
            "Enter a valid Jellyfin API key."
        );
        ensure!(
            url.is_empty()
                || key.is_some()
                || (current["url"] == url && current["has_key"] == true),
            "Enter the Jellyfin API key for this server."
        );
        let key = if url.is_empty() { Some("") } else { key };
        tx.execute("UPDATE server_connections SET url=?1,api_key=coalesce(?2,api_key),jellyfin_revision=jellyfin_revision+1
            WHERE id=1 AND (url!=?1 OR api_key!=coalesce(?2,api_key))",params![url,key])?;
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
        tx.execute("UPDATE server_connections SET mcp_hash=?1,mcp_revision=mcp_revision+1 WHERE id=1 AND mcp_hash!=?1",[hash])?;
    }
    let result = status(&tx)?;
    tx.commit()?;
    Ok(result)
}
