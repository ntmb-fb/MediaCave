use anyhow::{Result, bail, ensure};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use rusqlite::{Connection, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Condvar, LazyLock, Mutex},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const RENEW_INTERVAL: Duration = Duration::from_secs(24 * 3600);
const IDLE_CHECK_INTERVAL: Duration = Duration::from_secs(6 * 3600);

static LG_EPOCH: LazyLock<(Mutex<u64>, Condvar)> =
    LazyLock::new(|| (Mutex::new(0), Condvar::new()));

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .into()
});

pub(crate) fn notify_changed() {
    let (lock, cvar) = &*LG_EPOCH;
    let mut epoch = lock.lock().unwrap_or_else(|e| e.into_inner());
    *epoch = epoch.wrapping_add(1);
    cvar.notify_all();
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn api_base() -> String {
    std::env::var("MEDIACAVE_LG_DEVMODE_BASE_URL")
        .unwrap_or_else(|_| "https://developer.lge.com/secure".to_owned())
        .trim_end_matches('/')
        .to_owned()
}

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS lg_devmode_settings (
            id INTEGER PRIMARY KEY CHECK(id=1),
            enabled INTEGER NOT NULL DEFAULT 0 CHECK(enabled IN (0,1)),
            session_token TEXT NOT NULL DEFAULT '',
            last_renewed_at INTEGER NOT NULL DEFAULT 0,
            last_status TEXT NOT NULL DEFAULT '',
            revision INTEGER NOT NULL DEFAULT 0
         );
         INSERT OR IGNORE INTO lg_devmode_settings(id) VALUES(1);",
    )?;
    let env_token = std::env::var("MEDIACAVE_LG_DEVMODE_TOKEN")
        .unwrap_or_default()
        .trim()
        .to_owned();
    if !env_token.is_empty()
        && env_token.len() <= 1024
        && env_token.bytes().all(|b| b.is_ascii_graphic())
    {
        let env_enabled = matches!(
            std::env::var("MEDIACAVE_LG_DEVMODE_ENABLED")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "1" | "true" | "yes" | "on"
        );
        db.execute(
            "UPDATE lg_devmode_settings SET session_token=?1, enabled=CASE WHEN ?2 THEN 1 ELSE enabled END
             WHERE id=1 AND session_token=''",
            params![env_token, env_enabled],
        )?;
    }
    Ok(())
}

pub(crate) fn status(db: &Connection) -> rusqlite::Result<Value> {
    db.query_row(
        "SELECT enabled, session_token!='', last_renewed_at, last_status, revision
         FROM lg_devmode_settings WHERE id=1",
        [],
        |r| {
            Ok(json!({
                "enabled": r.get::<_, bool>(0)?,
                "has_token": r.get::<_, bool>(1)?,
                "last_renewed_at": r.get::<_, i64>(2)?,
                "last_status": r.get::<_, String>(3)?,
                "revision": r.get::<_, i64>(4)?,
            }))
        },
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    enabled: bool,
    session_token: Option<String>,
    revision: i64,
}

pub(crate) fn save(db: &mut Connection, args: Value) -> Result<Value> {
    let edit: Edit = serde_json::from_value(args)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let old = status(&tx)?;
    if old["revision"] != edit.revision {
        return Ok(json!({
            "error": "Settings changed. Reload the page before saving.",
            "conflict": true
        }));
    }
    let token = edit.session_token.as_deref().map(str::trim);
    if let Some(t) = token {
        ensure!(
            t.len() <= 1024 && t.bytes().all(|b| b.is_ascii_graphic()),
            "Enter a valid LG Developer Mode session token."
        );
    }
    let will_have_token = match token {
        Some(t) => !t.is_empty(),
        None => old["has_token"] == true,
    };
    ensure!(
        !edit.enabled || will_have_token,
        "Enter your LG Developer Mode session token before enabling auto-renew."
    );
    tx.execute(
        "UPDATE lg_devmode_settings
         SET enabled=?1, session_token=coalesce(?2, session_token), revision=revision+1
         WHERE id=1 AND (enabled!=?1 OR session_token!=coalesce(?2, session_token))",
        params![edit.enabled, token],
    )?;
    let updated = status(&tx)?;
    tx.commit()?;
    notify_changed();
    Ok(updated)
}

fn parse_reset_response(bytes: &[u8]) -> Result<()> {
    let body: Value = serde_json::from_slice(bytes)?;
    let ok = body["result"]
        .as_str()
        .is_some_and(|r| r.eq_ignore_ascii_case("success"))
        || body["errorCode"].as_str() == Some("200")
        || body["errorCode"].as_i64() == Some(200);
    if ok {
        return Ok(());
    }
    let reason = body["errorMsg"]
        .as_str()
        .or_else(|| body["errorCode"].as_str())
        .unwrap_or("Unexpected LG server response");
    bail!("{reason}");
}

fn call_reset(token: &str) -> Result<()> {
    let enc = utf8_percent_encode(token, NON_ALPHANUMERIC);
    let url = format!("{}/ResetDevModeSession.dev?sessionToken={enc}", api_base());
    let mut response = AGENT
        .get(&url)
        .call()
        .map_err(|_| anyhow::anyhow!("Could not reach LG Developer Mode server"))?;
    ensure!(
        response.status().is_success(),
        "LG Developer Mode server returned HTTP {}",
        response.status()
    );
    let bytes = response
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_to_vec()?;
    parse_reset_response(&bytes)
}

pub(crate) fn renew_now(db: &Connection) -> Result<Value> {
    let token: String = db.query_row(
        "SELECT session_token FROM lg_devmode_settings WHERE id=1",
        [],
        |r| r.get(0),
    )?;
    ensure!(
        !token.is_empty(),
        "Save an LG Developer Mode session token first."
    );
    match call_reset(&token) {
        Ok(()) => {
            db.execute(
                "UPDATE lg_devmode_settings SET last_renewed_at=?1, last_status='Renewed' WHERE id=1",
                [now_unix()],
            )?;
        }
        Err(err) => {
            let msg: String = err.to_string().chars().take(160).collect();
            let _ = db.execute(
                "UPDATE lg_devmode_settings SET last_status=?1 WHERE id=1",
                [format!("Failed: {msg}")],
            );
            return Err(err);
        }
    }
    notify_changed();
    Ok(status(db)?)
}

fn wait_epoch(duration: Duration) {
    let (lock, cvar) = &*LG_EPOCH;
    let start_epoch = *lock.lock().unwrap_or_else(|e| e.into_inner());
    let deadline = Instant::now() + duration;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if *guard != start_epoch {
            break;
        }
        let (guard, timeout) = cvar
            .wait_timeout_while(guard, remaining, |e| *e == start_epoch)
            .unwrap_or_else(|e| e.into_inner());
        if *guard != start_epoch || timeout.timed_out() {
            break;
        }
    }
}

pub(crate) fn start(db_path: &Path) -> Result<()> {
    let db_path = db_path.to_owned();
    thread::Builder::new()
        .name("lg-devmode-renew".into())
        .spawn(move || {
            loop {
                let wait_for = match (|| -> Result<Duration> {
                    let conn = Connection::open(&db_path)?;
                    conn.busy_timeout(Duration::from_secs(5))?;
                    let (enabled, has_token, last_renewed): (bool, bool, i64) = conn.query_row(
                        "SELECT enabled, session_token!='', last_renewed_at FROM lg_devmode_settings WHERE id=1",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )?;
                    if !enabled || !has_token {
                        return Ok(IDLE_CHECK_INTERVAL);
                    }
                    let elapsed = now_unix().saturating_sub(last_renewed);
                    let interval_secs = RENEW_INTERVAL.as_secs() as i64;
                    if elapsed < interval_secs {
                        let remain = (interval_secs - elapsed).max(60) as u64;
                        return Ok(Duration::from_secs(remain).min(RENEW_INTERVAL));
                    }
                    match renew_now(&conn) {
                        Ok(_) => Ok(RENEW_INTERVAL),
                        Err(err) => {
                            eprintln!("LG Dev Mode auto-renew: {err}");
                            Ok(IDLE_CHECK_INTERVAL)
                        }
                    }
                })() {
                    Ok(dur) => dur,
                    Err(err) => {
                        eprintln!("LG Dev Mode worker: {err}");
                        Duration::from_secs(300)
                    }
                };
                wait_epoch(wait_for);
            }
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_validates_token_toggle_and_revision() {
        let mut db = Connection::open_in_memory().unwrap();
        init(&db).unwrap();
        assert_eq!(status(&db).unwrap()["enabled"], false);
        assert_eq!(status(&db).unwrap()["has_token"], false);

        assert!(
            save(
                &mut db,
                json!({"enabled": true, "session_token": "", "revision": 0})
            )
            .is_err()
        );

        let saved = save(
            &mut db,
            json!({"enabled": true, "session_token": "dev-secret-123", "revision": 0}),
        )
        .unwrap();
        assert_eq!(saved["enabled"], true);
        assert_eq!(saved["has_token"], true);
        assert_eq!(saved["revision"], 1);
        assert!(!saved.to_string().contains("dev-secret-123"));

        let disabled = save(
            &mut db,
            json!({"enabled": false, "session_token": null, "revision": 1}),
        )
        .unwrap();
        assert_eq!(disabled["enabled"], false);
        assert_eq!(disabled["has_token"], true);
        assert_eq!(disabled["revision"], 2);

        let conflict = save(
            &mut db,
            json!({"enabled": true, "session_token": null, "revision": 0}),
        )
        .unwrap();
        assert_eq!(conflict["conflict"], true);
    }

    #[test]
    fn parses_lg_reset_responses() {
        assert!(parse_reset_response(br#"{"result":"success","errorCode":"200"}"#).is_ok());
        let err = parse_reset_response(
            br#"{"result":"fail","errorCode":"400","errorMsg":"Invalid session token"}"#,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Invalid session token"));
    }
}
