use crate::mcp::{PROTOCOL_VERSIONS, rpc_error};
use crate::tv::{App, Pilot};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Semaphore;

static WORKERS: Semaphore = Semaphore::const_new(2);
const GET: &str = "get_library_settings";
const BROWSE: &str = "browse_library_folders";
const SET: &str = "set_library_folders";

#[derive(Clone, Copy)]
pub(crate) enum Grid {
    Movies,
    Shows,
    Videos,
    Photos,
}

impl Grid {
    const ALL: [Self; 4] = [Self::Movies, Self::Shows, Self::Videos, Self::Photos];

    fn key(self) -> &'static str {
        match self {
            Self::Movies => "movies",
            Self::Shows => "shows",
            Self::Videos => "videos",
            Self::Photos => "photos",
        }
    }

    pub(crate) fn per_page(self, db: &Connection) -> rusqlite::Result<u8> {
        db.query_row(
            "SELECT per_page FROM grid_display WHERE section=?1",
            [self.key()],
            |row| row.get(0),
        )
    }
}

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS grid_display (
             section TEXT PRIMARY KEY, per_page INTEGER NOT NULL CHECK(per_page IN (4,8,12))
         );
         INSERT OR IGNORE INTO grid_display VALUES('movies',8),('shows',8),('videos',8),('photos',8);
         CREATE TABLE IF NOT EXISTS tv_client_display (
             client TEXT PRIMARY KEY CHECK(client IN ('web','lg','shield','mobile')),
             per_page INTEGER NOT NULL CHECK(per_page IN (8,10,12,15,20,24,30,36,48)),
             scale_percent INTEGER NOT NULL CHECK(scale_percent BETWEEN 25 AND 160)
         );
         CREATE TABLE IF NOT EXISTS performance_settings (
             id INTEGER PRIMARY KEY CHECK(id=1),
             scan_interval_minutes INTEGER NOT NULL DEFAULT 30 CHECK(scan_interval_minutes IN (5,15,30,60,180,360)),
             extract_embedded_subtitles INTEGER NOT NULL DEFAULT 1 CHECK(extract_embedded_subtitles IN (0,1)),
             preview_workers INTEGER NOT NULL DEFAULT 1 CHECK(preview_workers IN (1,2)),
             revision INTEGER NOT NULL DEFAULT 0
         );
         INSERT OR IGNORE INTO performance_settings(id) VALUES(1);",
    )?;
    let table_sql: String = db
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='tv_client_display'",
            [],
            |r| r.get(0),
        )
        .unwrap_or_default();
    if !table_sql.contains("'mobile'") || !table_sql.contains("BETWEEN 25 AND 160") {
        db.execute_batch(
            "BEGIN IMMEDIATE;
             CREATE TABLE tv_client_display_new (
                 client TEXT PRIMARY KEY CHECK(client IN ('web','lg','shield','mobile')),
                 per_page INTEGER NOT NULL CHECK(per_page IN (8,10,12,15,20,24,30,36,48)),
                 scale_percent INTEGER NOT NULL CHECK(scale_percent BETWEEN 25 AND 160)
             );
             INSERT INTO tv_client_display_new SELECT client, per_page, scale_percent FROM tv_client_display;
             DROP TABLE tv_client_display;
             ALTER TABLE tv_client_display_new RENAME TO tv_client_display;
             COMMIT;",
        )?;
    }
    db.execute_batch(
        "INSERT OR IGNORE INTO tv_client_display VALUES
             ('web',24,100),
             ('lg',15,100),
             ('shield',24,100),
             ('mobile',20,100);",
    )?;
    crate::personal::set_preview_workers(performance(db)?.preview_workers);
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Performance {
    pub(crate) scan_interval_minutes: u64,
    pub(crate) preview_workers: usize,
    pub(crate) revision: i64,
}

pub(crate) fn performance(db: &Connection) -> rusqlite::Result<Performance> {
    db.query_row(
        "SELECT scan_interval_minutes, preview_workers, revision
         FROM performance_settings WHERE id=1",
        [],
        |row| {
            Ok(Performance {
                scan_interval_minutes: row.get::<_, i64>(0)? as u64,
                preview_workers: row.get::<_, i64>(1)? as usize,
                revision: row.get(2)?,
            })
        },
    )
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PerformanceEdit {
    scan_interval_minutes: u64,
    preview_workers: usize,
    revision: i64,
}

fn save_performance(db: &mut Connection, args: Value) -> anyhow::Result<Value> {
    let edit: PerformanceEdit = serde_json::from_value(args)?;
    anyhow::ensure!(
        matches!(edit.scan_interval_minutes, 5 | 15 | 30 | 60 | 180 | 360),
        "Choose a supported library scan interval."
    );
    anyhow::ensure!(
        matches!(edit.preview_workers, 1 | 2),
        "Choose 1 or 2 preview workers."
    );
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let old = performance(&tx)?;
    if old.revision != edit.revision {
        return Ok(
            json!({"error":"Settings changed. Reload the page before saving.","conflict":true}),
        );
    }
    tx.execute(
        "UPDATE performance_settings
         SET scan_interval_minutes=?1, preview_workers=?2, revision=revision+1
         WHERE id=1 AND (scan_interval_minutes!=?1 OR preview_workers!=?2)",
        rusqlite::params![
            edit.scan_interval_minutes as i64,
            edit.preview_workers as i64,
        ],
    )?;
    let updated = performance(&tx)?;
    tx.commit()?;
    Ok(serde_json::to_value(updated)?)
}

fn grid_display(db: &Connection) -> rusqlite::Result<Value> {
    let mut result = serde_json::Map::new();
    for grid in Grid::ALL {
        result.insert(grid.key().into(), json!(grid.per_page(db)?));
    }
    Ok(Value::Object(result))
}

const TV_CLIENTS: [&str; 4] = ["web", "lg", "shield", "mobile"];

pub(crate) fn tv_display(db: &Connection) -> rusqlite::Result<Value> {
    let mut stmt = db.prepare("SELECT client, per_page, scale_percent FROM tv_client_display")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;
    let mut result = serde_json::Map::new();
    for row in rows {
        let (client, per_page, scale_percent) = row?;
        result.insert(
            client,
            json!({
                "per_page": per_page,
                "scale_percent": scale_percent,
            }),
        );
    }
    Ok(Value::Object(result))
}

fn save_tv_display(db: &mut Connection, args: Value) -> anyhow::Result<Value> {
    let mut updates = Vec::with_capacity(TV_CLIENTS.len());
    for client in TV_CLIENTS {
        let entry = &args[client];
        if client == "mobile" && entry.is_null() {
            continue;
        }
        let Some(per_page) = entry["per_page"]
            .as_i64()
            .filter(|n| matches!(n, 8 | 10 | 12 | 15 | 20 | 24 | 30 | 36 | 48))
        else {
            anyhow::bail!("Choose a supported items-per-page value for each device.");
        };
        let Some(scale_percent) = entry["scale_percent"]
            .as_i64()
            .filter(|n| (25..=160).contains(n))
        else {
            anyhow::bail!("Choose a UI scale between 25% and 160% for each device.");
        };
        updates.push((client, per_page, scale_percent));
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    for (client, per_page, scale_percent) in updates {
        tx.execute(
            "UPDATE tv_client_display SET per_page=?1, scale_percent=?2 WHERE client=?3",
            rusqlite::params![per_page, scale_percent, client],
        )?;
    }
    let updated = tv_display(&tx)?;
    tx.commit()?;
    Ok(updated)
}

pub(crate) fn routes() -> Router<Arc<Pilot>> {
    Router::new()
        .route("/settings", get(page))
        .route("/settings/", get(page))
        .route("/settings/mcp-client.mjs", get(bridge))
        .route("/settings/api/{method}", post(api))
        .route("/mcp/settings", post(mcp))
}

async fn page() -> Html<&'static str> {
    Html(include_str!("settings.html"))
}

async fn bridge() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/javascript"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=mediacave-settings-mcp.mjs",
            ),
        ],
        include_str!("../examples/mediacave-settings-mcp.mjs"),
    )
}

fn check_origin(app: &Pilot, headers: &HeaderMap) -> Result<(), StatusCode> {
    if let Some(origin) = headers.get(header::ORIGIN)
        && origin.as_bytes() != app.base.as_bytes()
    {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
}

fn is_anonymous_volume_root(root: &str) -> bool {
    let mut parts = root.split('/');
    while let Some(seg) = parts.next() {
        if seg == "volumes"
            && let Some(id) = parts.next()
            && id.len() == 64
            && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && parts.next() == Some("_data")
        {
            return true;
        }
    }
    false
}

fn mountinfo_has_anonymous_volume(mountinfo: &str, target_dir: &str) -> bool {
    let normalized = target_dir.trim_end_matches('/');
    let target = if normalized.is_empty() {
        "/"
    } else {
        normalized
    };
    let mut best_len = 0usize;
    let mut best_root = "";
    for line in mountinfo.lines() {
        let mut fields = line.split_whitespace();
        let (Some(_id), Some(_parent), Some(_dev), Some(root), Some(mp)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            continue;
        };
        let matches = mp == "/"
            || target == mp
            || (mp != "/"
                && target.starts_with(mp)
                && target.as_bytes().get(mp.len()) == Some(&b'/'));
        if matches && mp.len() >= best_len {
            best_len = mp.len();
            best_root = root;
        }
    }
    best_len > 0 && is_anonymous_volume_root(best_root)
}

fn state_is_persistent(db_path: &std::path::Path) -> bool {
    if !std::path::Path::new("/.dockerenv").exists() {
        return true;
    }
    use std::os::unix::fs::MetadataExt;
    let dir = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let (Ok(dir_meta), Ok(root_meta)) = (std::fs::metadata(dir), std::fs::metadata("/")) else {
        return true;
    };
    if dir_meta.dev() == root_meta.dev() {
        return false;
    }
    if let Ok(mountinfo) = std::fs::read_to_string("/proc/self/mountinfo") {
        let resolved = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        if mountinfo_has_anonymous_volume(&mountinfo, &resolved.to_string_lossy()) {
            return false;
        }
    }
    true
}

fn checkpoint_wal(db: &Connection) {
    let _ = db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
}

async fn execute(app: Arc<Pilot>, method: String, args: Value) -> Result<Value, StatusCode> {
    if !args.is_object() {
        return Ok(json!({"error":"Invalid library settings operation or arguments."}));
    }
    let permit = WORKERS
        .acquire()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut roots = app.personal.clone();
        for (key, path) in [("film", &app.film), ("series", &app.series)] {
            if let Some(path) = path {
                roots.insert(key.to_owned(), path.clone());
            }
        }
        let mut db = rusqlite::Connection::open(&app.db_path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        if method == "save_grid_display" {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            for grid in Grid::ALL {
                let Some(count @ (4 | 8 | 12)) = args[grid.key()].as_i64() else {
                    return Ok(
                        json!({"error":"Choose 4, 8, or 12 items per page for each section."}),
                    );
                };
                tx.execute(
                    "UPDATE grid_display SET per_page=?1 WHERE section=?2",
                    (count, grid.key()),
                )?;
            }
            let result = grid_display(&tx)?;
            tx.commit()?;
            checkpoint_wal(&db);
            return Ok(result);
        }
        if method == "get_grid_display" {
            return Ok(grid_display(&db)?);
        }
        if method == "get_tv_display" {
            return Ok(tv_display(&db)?);
        }
        if method == "save_tv_display" {
            let result =
                save_tv_display(&mut db, args).unwrap_or_else(|e| json!({"error": e.to_string()}));
            if result.get("error").is_none() {
                checkpoint_wal(&db);
            }
            return Ok(result);
        }
        if method == "get_performance_settings" {
            return Ok(serde_json::to_value(performance(&db)?)?);
        }
        if method == "save_performance_settings" {
            let result =
                save_performance(&mut db, args).unwrap_or_else(|e| json!({"error":e.to_string()}));
            if result.get("error").is_none() {
                if let Some(workers) = result["preview_workers"].as_u64() {
                    crate::personal::set_preview_workers(workers as usize);
                }
                checkpoint_wal(&db);
                crate::importer::notify_settings_changed();
            }
            return Ok(result);
        }
        if method == "get_ai_connection" {
            return Ok(crate::assistant::status(&db)?);
        }
        if method == "save_ai_connection" {
            let result = crate::assistant::save(&mut db, args)
                .unwrap_or_else(|e| json!({"error":e.to_string()}));
            if result.get("error").is_none() {
                checkpoint_wal(&db);
            }
            return Ok(result);
        }
        if method == "get_connections" {
            let mut result = crate::connections::status(&db)?;
            if let Some(obj) = result.as_object_mut() {
                obj.insert(
                    "state_persistent".into(),
                    json!(state_is_persistent(&app.db_path)),
                );
            }
            return Ok(result);
        }
        if method == "fetch_tmdb_now" {
            let mut result = crate::connections::trigger_tmdb_refresh(&mut db)
                .unwrap_or_else(|e| json!({"error":e.to_string()}));
            if result.get("error").is_none() {
                checkpoint_wal(&db);
                crate::importer::notify_settings_changed();
                if let Some(obj) = result.as_object_mut() {
                    obj.insert(
                        "state_persistent".into(),
                        json!(state_is_persistent(&app.db_path)),
                    );
                }
            }
            return Ok(result);
        }
        if method == "get_lg_devmode" {
            return Ok(crate::lg_devmode::status(&db)?);
        }
        if method == "save_lg_devmode" {
            let result = crate::lg_devmode::save(&mut db, args)
                .unwrap_or_else(|e| json!({"error":e.to_string()}));
            if result.get("error").is_none() {
                checkpoint_wal(&db);
            }
            return Ok(result);
        }
        if method == "renew_lg_devmode_now" {
            let result = crate::lg_devmode::renew_now(&db)
                .unwrap_or_else(|e| json!({"error":e.to_string()}));
            if result.get("error").is_none() {
                checkpoint_wal(&db);
            }
            return Ok(result);
        }
        if matches!(
            method.as_str(),
            "save_tmdb" | "save_subtitles_providers" | "save_mcp_access"
        ) {
            let mut result = crate::connections::update(&mut db, &method, args)
                .unwrap_or_else(|e| json!({"error":e.to_string()}));
            if result.get("error").is_none() {
                checkpoint_wal(&db);
                if method == "save_tmdb" {
                    crate::importer::notify_settings_changed();
                }
                if let Some(obj) = result.as_object_mut() {
                    obj.insert(
                        "state_persistent".into(),
                        json!(state_is_persistent(&app.db_path)),
                    );
                }
            }
            return Ok(result);
        }
        let result = crate::importer::policy::execute(&mut db, &roots, &method, &args)
            .unwrap_or_else(|err| json!({"error":err.to_string()}));
        if method == SET && result.get("error").is_none() {
            checkpoint_wal(&db);
            crate::importer::notify_settings_changed();
        }
        Ok::<_, anyhow::Error>(result)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(|e| {
        eprintln!("Library settings: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })
}

async fn api(
    State(app): App,
    headers: HeaderMap,
    Path(method): Path<String>,
    Json(args): Json<Value>,
) -> Result<Response, StatusCode> {
    check_origin(&app, &headers)?;
    let result = execute(app, method, args).await?;
    let status = if result["conflict"] == true {
        StatusCode::CONFLICT
    } else if result.get("error").is_some() {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::OK
    };
    Ok((status, Json(result)).into_response())
}

fn tool_list() -> Value {
    let source =
        json!({"type":"string","description":"Mounted source ID from get_library_settings."});
    let policy = json!({"type":"object","required":["select_all","rules","regex"],"additionalProperties":false,"properties":{
        "select_all":{"type":"boolean","description":"Default selection including future subfolders."},
        "rules":{"type":"object","additionalProperties":{"type":"boolean"},"description":"Relative folder paths override inherited choices. Astro/* covers descendants only. More specific rules win."},
        "regex":{"type":"string","maxLength":256,"description":"Optional Rust regex matching the relative directory containing a file. The root is a dot."}}});
    let tool = |name, desc, props: Value, required: Vec<&str>| json!({"name":name,"description":desc,"annotations":{"readOnlyHint":name!=SET,"openWorldHint":false},"inputSchema":{"type":"object","properties":props,"required":required,"additionalProperties":false}});
    json!({"tools":[tool(GET,"Read mounted sources, saved policies and revisions.",json!({}),vec![]),
    tool(BROWSE,"List immediate subfolders and preview an optional draft policy.",json!({"source":source,"path":{"type":"string","description":"Relative directory, empty for root."},"policy":policy}),vec!["source"]),
    tool(SET,"Replace one source policy and trigger its import. Preserve existing rules for unrelated folders.",json!({"source":source,"policy":policy,"revision":{"type":"integer","minimum":0}}),vec!["source","policy","revision"])]})
}

async fn mcp(
    State(app): App,
    headers: HeaderMap,
    Json(req): Json<Value>,
) -> Result<Response, StatusCode> {
    check_origin(&app, &headers)?;
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    if !tokio::task::block_in_place(|| crate::connections::mcp_authorized(&app.database(), token))
        .map_err(crate::tv::internal)?
    {
        return Err(StatusCode::UNAUTHORIZED);
    }

    let id = req["id"].clone();
    let Some(method) = req["method"].as_str().filter(|_| req["jsonrpc"] == "2.0") else {
        return Ok(Json(rpc_error(id, -32600, "Invalid request")).into_response());
    };
    if req.get("id").is_none() {
        return Ok(StatusCode::ACCEPTED.into_response());
    }
    let params = &req["params"];
    let result = match method {
        "initialize" => {
            let v = params["protocolVersion"].as_str().unwrap_or_default();
            json!({"protocolVersion": if PROTOCOL_VERSIONS.contains(&v){v}else{PROTOCOL_VERSIONS[0]},"serverInfo":{"name":"MediaCave Library Settings","version":env!("CARGO_PKG_VERSION")},"capabilities":{"tools":{}}})
        }
        "ping" => json!({}),
        "tools/list" => tool_list(),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or_default();
            if !matches!(name, GET | BROWSE | SET) {
                return Ok(Json(rpc_error(id, -32602, "Unknown library tool")).into_response());
            }
            let value = execute(
                app,
                name.to_owned(),
                params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({})),
            )
            .await?;
            json!({"content":[{"type":"text","text":value.to_string()}],"structuredContent":value,"isError":value.get("error").is_some()})
        }
        _ => return Ok(Json(rpc_error(id, -32601, "Method not found")).into_response()),
    };
    Ok(Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn performance_settings_validate_and_track_revisions() {
        let mut db = Connection::open_in_memory().unwrap();
        init(&db).unwrap();
        let initial = performance(&db).unwrap();
        assert_eq!(initial.scan_interval_minutes, 30);
        assert_eq!(initial.preview_workers, 1);
        assert_eq!(initial.revision, 0);

        let invalid = save_performance(
            &mut db,
            json!({"scan_interval_minutes": 7, "preview_workers": 1, "revision": 0}),
        );
        assert!(invalid.is_err());

        let saved = save_performance(
            &mut db,
            json!({"scan_interval_minutes": 60, "preview_workers": 2, "revision": 0}),
        )
        .unwrap();
        assert_eq!(saved["scan_interval_minutes"], 60);
        assert_eq!(saved["preview_workers"], 2);
        assert_eq!(saved["revision"], 1);

        let conflict = save_performance(
            &mut db,
            json!({"scan_interval_minutes": 15, "preview_workers": 1, "revision": 0}),
        )
        .unwrap();
        assert_eq!(conflict["conflict"], true);
    }

    #[test]
    fn tv_display_and_mountinfo_persistence() {
        let mut db = Connection::open_in_memory().unwrap();
        // Simulate an existing v1.0.6 database before migration
        db.execute_batch(
            "CREATE TABLE tv_client_display (
                 client TEXT PRIMARY KEY CHECK(client IN ('web','lg','shield')),
                 per_page INTEGER NOT NULL CHECK(per_page IN (8,10,12,15,20,24,30,36,48)),
                 scale_percent INTEGER NOT NULL CHECK(scale_percent BETWEEN 60 AND 160)
             );
             INSERT INTO tv_client_display VALUES ('web',24,100),('lg',15,100),('shield',24,100);",
        )
        .unwrap();
        init(&db).unwrap();
        let initial = tv_display(&db).unwrap();
        assert_eq!(initial["web"]["per_page"], 24);
        assert_eq!(initial["lg"]["per_page"], 15);
        assert_eq!(initial["shield"]["per_page"], 24);
        assert_eq!(initial["mobile"]["per_page"], 20);
        assert_eq!(initial["lg"]["scale_percent"], 100);

        let updated = save_tv_display(
            &mut db,
            json!({
                "web": {"per_page": 30, "scale_percent": 25},
                "lg": {"per_page": 10, "scale_percent": 120},
                "shield": {"per_page": 36, "scale_percent": 110},
                "mobile": {"per_page": 12, "scale_percent": 80},
            }),
        )
        .unwrap();
        assert_eq!(updated["web"]["scale_percent"], 25);
        assert_eq!(updated["lg"]["per_page"], 10);
        assert_eq!(updated["lg"]["scale_percent"], 120);
        assert_eq!(updated["shield"]["per_page"], 36);
        assert_eq!(updated["mobile"]["per_page"], 12);
        assert_eq!(updated["mobile"]["scale_percent"], 80);

        assert!(
            save_tv_display(
                &mut db,
                json!({
                    "web": {"per_page": 99, "scale_percent": 100},
                    "lg": {"per_page": 15, "scale_percent": 100},
                    "shield": {"per_page": 24, "scale_percent": 100},
                }),
            )
            .is_err()
        );

        let anon_mount = "101 99 8:1 /docker/volumes/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef/_data /state rw - ext4 /dev/sda1 rw";
        assert!(mountinfo_has_anonymous_volume(anon_mount, "/state"));

        let named_mount =
            "101 99 8:1 /docker/volumes/mediacave-state/_data /state rw - ext4 /dev/sda1 rw";
        assert!(!mountinfo_has_anonymous_volume(named_mount, "/state"));

        let bind_mount = "101 99 8:1 /volume1/docker/mediacave/state /state rw - ext4 /dev/sda1 rw";
        assert!(!mountinfo_has_anonymous_volume(bind_mount, "/state"));
    }
}
