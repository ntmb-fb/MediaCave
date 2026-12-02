use std::{
    io::{self, BufRead, Write},
    path::Path,
};

use anyhow::Result;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::catalog;

pub(crate) const PROTOCOL_VERSIONS: &[&str] =
    &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

pub fn run(db_path: &Path, profile: &str) -> Result<()> {
    let db = catalog::open_readonly(db_path, profile)?;
    let mut output = io::stdout().lock();

    for line in io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str(&line) {
            Ok(request) => handle(&db, profile, request),
            Err(_) => Some(rpc_error(Value::Null, -32700, "Invalid JSON")),
        };
        if let Some(response) = response {
            serde_json::to_writer(&mut output, &response)?;
            writeln!(&mut output)?;
            output.flush()?;
        }
    }
    Ok(())
}

fn handle(db: &Connection, profile: &str, request: Value) -> Option<Value> {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = request
        .get("method")
        .and_then(Value::as_str)
        .filter(|_| request["jsonrpc"] == "2.0")
    else {
        return Some(rpc_error(id, -32600, "Invalid request"));
    };
    request.get("id")?;
    let params = &request["params"];
    let result = match method {
        "initialize" => {
            let Some(requested) = params["protocolVersion"].as_str() else {
                return Some(rpc_error(id, -32602, "protocolVersion is required"));
            };
            let version = if PROTOCOL_VERSIONS.contains(&requested) {
                requested
            } else {
                PROTOCOL_VERSIONS[0]
            };
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "BuiMediaCave", "version": env!("CARGO_PKG_VERSION") },
                "instructions": "Use the catalog to find or suggest movies and answer questions. Use movie_details with a result's ID for more context. Report missing metadata as unknown."
            })
        }
        "ping" => json!({}),
        "tools/list" => list_tools(),
        "tools/call" => {
            let Some(name) = params["name"].as_str() else {
                return Some(rpc_error(id, -32602, "Tool name is required"));
            };
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match call_tool(db, profile, name, arguments) {
                Ok(data) => json!({
                    "content": [{ "type": "text", "text": serde_json::to_string(&data).expect("JSON value") }],
                    "structuredContent": data,
                }),
                Err(error) => json!({
                    "isError": true, "content": [{ "type": "text", "text": error.to_string() }]
                }),
            }
        }
        _ => return Some(rpc_error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

pub(crate) fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

pub(crate) fn list_tools() -> Value {
    let filters = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "query": { "type": "string", "description": "Words to match in titles, summaries, genres, cast, or director." },
            "genre": { "type": "string", "description": "Exact catalog genre, ignoring case." },
            "actor": { "type": "string", "description": "Actor or actress name, or part of it, ignoring case and accents. Matches the cast list only." },
            "max_runtime_minutes": { "type": "integer", "minimum": 1 },
            "unwatched_only": { "type": "boolean" },
            "limit": { "type": "integer", "minimum": 1, "maximum": 30 }
        }
    });
    let read_only = json!({"readOnlyHint": true, "openWorldHint": false});
    json!({
        "tools": [
            {
                "name": "search_movies",
                "description": "Find movies in the NAS catalog and show progress for the connected profile.",
                "inputSchema": filters,
                "annotations": read_only
            },
            {
                "name": "recommend_movies",
                "description": "Find movies to recommend from the NAS catalog. Defaults to movies the profile has not finished.",
                "inputSchema": filters,
                "annotations": read_only
            },
            {
                "name": "movie_details",
                "description": "Read one movie's catalog facts and the connected profile's progress by ID.",
                "inputSchema": {
                    "type": "object", "additionalProperties": false,
                    "required": ["id"], "properties": { "id": {"type": "string"} }
                },
                "annotations": read_only
            }
        ]
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filters {
    query: Option<String>,
    genre: Option<String>,
    actor: Option<String>,
    max_runtime_minutes: Option<u32>,
    unwatched_only: Option<bool>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Details {
    id: String,
}

pub(crate) fn call_tool(
    db: &Connection,
    profile: &str,
    name: &str,
    arguments: Value,
) -> Result<Value> {
    if name == "movie_details" {
        let details: Details = serde_json::from_value(arguments)?;
        let movie = catalog::entries(db, profile, Some(&details.id))?.pop();
        return Ok(json!({"profile": profile, "movie": movie}));
    }
    anyhow::ensure!(
        matches!(name, "search_movies" | "recommend_movies"),
        "Unknown read-only tool: {name}"
    );
    let filters: Filters = serde_json::from_value(arguments)?;
    let limit = filters.limit.unwrap_or(12);
    anyhow::ensure!((1..=30).contains(&limit), "Limit must be between 1 and 30");
    anyhow::ensure!(
        filters.max_runtime_minutes != Some(0),
        "Maximum runtime must be positive"
    );
    let recommend = name == "recommend_movies";
    let unwatched_only = filters.unwatched_only.unwrap_or(recommend);
    let query = filters.query.as_deref().unwrap_or_default().to_lowercase();
    let genre = filters
        .genre
        .map(|genre| genre.trim().to_lowercase())
        .filter(|genre| !genre.is_empty());
    let mut entries = catalog::entries(db, profile, None)?;
    entries.retain(|entry| {
        let movie = &entry.movie;
        if (unwatched_only && entry.playback.watched)
            || genre.as_ref().is_some_and(|genre| {
                !movie
                    .genres
                    .iter()
                    .any(|value| value.to_lowercase() == *genre)
            })
            || filters
                .actor
                .as_deref()
                .is_some_and(|actor| !actor.trim().is_empty() && !movie.has_actor(actor))
            || filters
                .max_runtime_minutes
                .is_some_and(|max| !movie.runtime_minutes.is_some_and(|runtime| runtime <= max))
        {
            return false;
        }
        let text = format!(
            "{} {} {} {} {}",
            movie.title,
            movie.overview.as_deref().unwrap_or_default(),
            movie.director.as_deref().unwrap_or_default(),
            movie.genres.join(" "),
            movie.cast.join(" ")
        );
        let text = catalog::fold(&text);
        catalog::fold(&query)
            .split_whitespace()
            .all(|word| text.contains(word))
    });
    if recommend {
        entries.sort_by_key(|entry| {
            (
                entry.playback.watched,
                entry.playback.position_seconds == 0.0,
            )
        });
    }
    entries.truncate(limit);
    Ok(json!({"profile": profile, "movies": entries}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_genre_filter_does_not_exclude_movies() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE movies(id TEXT PRIMARY KEY, metadata TEXT NOT NULL);
             CREATE TABLE playback(profile TEXT, movie TEXT, position REAL, duration REAL, watched INTEGER);",
        )
        .unwrap();
        let movie = json!({"id":"moon","title":"Moon","genres":["Science Fiction"]});
        db.execute("INSERT INTO movies VALUES('moon',?1)", [movie.to_string()])
            .unwrap();

        for tool in ["search_movies", "recommend_movies"] {
            for blank in ["", "   "] {
                let result = call_tool(&db, "household", tool, json!({"genre": blank})).unwrap();
                assert_eq!(result["movies"].as_array().unwrap().len(), 1);
            }
        }
    }

    #[test]
    fn actor_filter_matches_cast_names_without_accents() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE movies(id TEXT PRIMARY KEY, metadata TEXT NOT NULL);
             CREATE TABLE playback(profile TEXT, movie TEXT, position REAL, duration REAL, watched INTEGER);",
        )
        .unwrap();
        for movie in [
            json!({"id":"volver","title":"Volver","cast":["Penélope Cruz","Carmen Maura"],
                   "cast_photos":{"Penélope Cruz":"/pc.jpg"}}),
            json!({"id":"big","title":"Big","cast":["Tom Hanks"],"overview":"Cruz control"}),
        ] {
            db.execute(
                "INSERT INTO movies VALUES(?1,?2)",
                [movie["id"].as_str().unwrap(), &movie.to_string()],
            )
            .unwrap();
        }
        let ids = |args: Value| -> Vec<String> {
            call_tool(&db, "household", "search_movies", args).unwrap()["movies"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["id"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(ids(json!({"actor": "penelope cruz"})), ["volver"]);
        assert_eq!(ids(json!({"actor": "Cruz"})), ["volver"]);
        assert_eq!(ids(json!({"actor": "hanks"})), ["big"]);
        assert!(ids(json!({"actor": "Meryl"})).is_empty());
        // The free-text query also ignores accents.
        assert_eq!(ids(json!({"query": "penelope"})), ["volver"]);
        // MCP answers leave out the portrait paths.
        let result =
            call_tool(&db, "household", "search_movies", json!({"actor": "cruz"})).unwrap();
        assert!(result["movies"][0].get("cast_photos").is_none());
    }
}
