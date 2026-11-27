use crate::mcp::{PROTOCOL_VERSIONS, rpc_error};
use crate::tv::{App, Pilot};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Semaphore;

static WORKERS: Semaphore = Semaphore::const_new(2);
const GET: &str = "get_library_settings";
const BROWSE: &str = "browse_library_folders";
const SET: &str = "set_library_folders";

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
        if method == "get_connections" {
            return Ok(crate::connections::status(&db)?);
        }
        if matches!(method.as_str(), "save_jellyfin" | "save_mcp_access") {
            return Ok(crate::connections::update(&mut db, &method, args)
                .unwrap_or_else(|e| json!({"error":e.to_string()})));
        }
        Ok::<_, anyhow::Error>(
            crate::importer::policy::execute(&mut db, &roots, &method, &args)
                .unwrap_or_else(|err| json!({"error":err.to_string()})),
        )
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
