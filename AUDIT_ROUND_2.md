# Repository Audit Round 2: `ntmb-fb/MediaCave` (`v0.5.0` / `f330249`)

**Scope & Baseline**
- Audited `HEAD` (`f330249`, `v0.5.0`) against `handoff.md` and `AUDIT.md` (`v0.4.0`), covering the new `v0.5.0` modules (`src/ask.rs`, `src/assistant.rs`, `src/home.rs`, `src/details.rs`, `src/mcp.rs`, `src/settings.rs`, `src/settings.html`, `src/msx/ask.html`, `src/msx/ask-plugin.html`) as well as existing runtime, cache, importer, and playback code (`src/tv.rs`, `src/cache.rs`, `src/importer/jellyfin.rs`).
- Verified that all 11 High/Medium findings and Low-severity items from Round 1 (`AUDIT.md`) were resolved in `v0.4.1–v0.5.0` (multi-threaded Tokio with `block_in_place`/`spawn_blocking`, `media_command` process-group timeouts, ImageMagick stdin + resource limits, `Origin: null` removal, self-hosted SRI-pinned MSX scripts, restart-safe catalog persistence, `/state` cache GC, per-track UTF-8 subtitle validation, push/PR CI with SHA-pinned `actions/checkout`, and removal of `addons/service.mediacave/service.py` — note an empty untracked-clean local directory `addons/service.mediacave/` remains on disk).

---

## Round 2 Findings & Fixes Applied

### High-Severity Findings

1. **Custom OpenAI models rejected with HTTP 400 (`reasoning_effort: "none"`) and zero-argument/non-string tool calls failing**
   - **Where:** `src/assistant.rs` (`Client::answer_using`)
   - **Impact:**
     - `reasoning_effort: "none"` was unconditionally sent for every OpenAI model, which causes non-reasoning/older OpenAI models (e.g. `gpt-4o-mini`, `gpt-4.1-mini`, `o4-mini`) to fail with HTTP 400.
     - OpenAI/Gemini/DeepSeek tool calls with empty (`""`) or `null` arguments deserialized to `Value::Null`, failing `serde_json::from_value::<Filters>(Null)` in `mcp::call_tool` (e.g. zero-arg `recommend_movies`).
     - OpenAI-compatible array `content` parts were dropped (`as_str()` returned `None`), Claude `thinking` blocks could be concatenated or missing `text` filtering, and Gemini OpenAI-compat `extra_content` (e.g. `thought_signature`) was stripped when echoing `tool_calls`.
   - **Fix:**
     - Only send `reasoning_effort: "none"` when `self.model == Provider::Openai.default_model()`.
     - Added `parse_tool_args()` so `Null`, empty/whitespace strings, and JSON objects map cleanly to `{}` or the parsed object for both Claude (`input`) and OpenAI-compatible (`arguments`) calls.
     - Added `content_text()` to extract text from both string and `[{"type":"text","text":...}]` arrays, filtered Claude blocks to `block["type"] == "text"`, and preserved `extra_content` alongside `reasoning_content`.
     - Added `#[serde(default)]` to `Edit::model` so omitting `model` in `save_ai_connection` defaults cleanly, and collapsed accidental multi-space wrapping in `INSTRUCTIONS`.

2. **Blank `genre` argument in MCP catalog tools excludes all movies**
   - **Where:** `src/mcp.rs` (`call_tool`)
   - **Impact:** Calling `search_movies` or `recommend_movies` with `"genre": ""` or whitespace filtered out every movie because no movie had a blank genre string.
   - **Fix:** `.filter(|genre| !genre.is_empty())` after trimming/lowercasing `filters.genre`.

---

### Medium-Severity Findings

3. **Ask MediaCave follow-up lost Shield/VLC mode, broke expired-session UI, and failed to reuse phone tab**
   - **Where:** `src/ask.rs`, `src/msx/ask-plugin.html`, `src/msx/ask.html`
   - **Impact:**
     - `follow_up_tile()` and `no_results()` emitted `follow-<id>` without `shield`, causing **Ask again** results on Shield to drop `shield=true` (hiding the **Play in VLC** button).
     - On an expired session, `ask-plugin.html` returned a malformed MSX page (`items` at top level without `pages` or item `layout`) and dispatched `interaction:new@...`, also losing Shield mode.
     - Missing `try/catch` around `JSON.parse` in `ask-plugin.html` could wedge polling on malformed responses.
     - In `ask.html`, HTTP `409 Conflict` (submitting on the phone before selecting **Ask again** on the TV) showed `"Enter a title or try a shorter question."`, and on phone submission (`204`), the Submit button stayed disabled—preventing follow-up questions on the same phone tab.
     - `phone_qr()` ran synchronous PNG encoding directly on the Tokio worker thread, and `submit()`/`search()` silently swallowed provider/catalog errors without stderr logging.
   - **Fix:**
     - Encoded `follow-{shield|tv}-{id}` in `follow_up_tile()` / `no_results()` and updated `ask-plugin.html` to parse `(shield|tv)`, return a valid `pages` layout on expiry while preserving mode, and wrap `JSON.parse` in `try/catch`.
     - Updated `ask.html` to show a clear prompt on HTTP `409` and clear/re-enable the input for phone follow-ups on `204`.
     - Offloaded QR PNG generation in `phone_qr()` to `tokio::task::spawn_blocking`, and logged search/provider errors via `eprintln!` (without secrets).

4. **Unescaped `{...}` and newlines in movie metadata/track names corrupt MSX text rendering**
   - **Where:** `src/details.rs` (`overview`, `stream_text`, `media_info`, `probe`)
   - **Impact:**
     - Movie overviews, genres, directors, cast names, filenames, stream titles, or subtitle labels containing `{...}` were interpreted by Media Station X as formatting tags (`{ico:...}`, `{txt:...}`), and raw newlines in plots were not converted to `{br}`.
     - `ffprobe` in `details::probe` lacked `.stdin(Stdio::null())`, and negative/NaN durations could cast to `u64` unchecked.
   - **Fix:**
     - Added `escape_msx` and `escape_msx_multiline` in `src/details.rs`, escaping user/media strings while preserving `{ico:msx-white:...}` badges.
     - Added `.stdin(std::process::Stdio::null())` to `probe()` and guarded `duration` with `is_finite() && >= 0.0`.

5. **Cache cleanup SQLite `busy_timeout`, null `jellyfin_id`, and corrupt Jellyfin cache recovery**
   - **Where:** `src/cache.rs` (`collect`), `src/importer/jellyfin.rs` (`library`)
   - **Impact:**
     - `cache::collect` opened a read-only SQLite connection without `busy_timeout`, risking transient `SQLITE_BUSY` failures during concurrent importer writes, and concatenated `jellyfin_id` without `IS NOT NULL`.
     - A truncated or corrupt `library-*.json` cache file caused `jellyfin::library()` to fail every scan until the 1-hour TTL expired.
   - **Fix:**
     - Set `db.busy_timeout(Duration::from_secs(5))` and added `assets->>'jellyfin_id' IS NOT NULL` to both `art` query branches in `src/cache.rs`.
     - On JSON parse failure of `library-*.json` in `src/importer/jellyfin.rs`, log the error, delete the corrupt cache file, and return `Ok(HashMap::new())` so the next scan recovers immediately.

---

### Low-Severity Findings

6. **Episode completion timestamp, VLC position clamping, and Settings double-submit guards**
   - **Where:** `src/tv.rs` (`play`, `progress`), `src/settings.html`
   - **Fix:**
     - Clamped VLC `position` in `tv::play` using `(position.max(0.0) * 1000.0).round().min(f64::from(i32::MAX)) as i32`.
     - Updated `tv::progress` episode-ended `UPDATE playback` to also update `last_played = cast(unixepoch('subsec') * 1000 AS INTEGER)`.
     - Cleared stale `#aiStatus` on submit and disabled Jellyfin/MCP action buttons while requests are in flight in `src/settings.html`.

---

## Verification

All checks ran after the final code/test edits and passed:

- `cargo fmt --check` — passed
- `cargo clippy --offline --locked --all-targets -- -D warnings` — passed (0 warnings)
- `cargo test --offline --locked` — **12/12** unit tests passed (including 4 new regression tests in `assistant::tests`, `mcp::tests`, `ask::tests`, and `details::tests`)
- `cargo build --offline --locked` — passed
- `python3 tests/movie_browsing.py target/debug/bui-media-cave pilot-media examples/pilot.json` — passed (including new assertions for `follow-shield-`/`follow-tv-` action IDs, `409` before `/follow-up`, and second-turn `/follow-up` search)
- `python3 tests/series_playback.py target/debug/bui-media-cave pilot-media` — passed
- `python3 tests/library_import.py target/debug/bui-media-cave pilot-media examples/pilot.json` — passed
- `python3 tests/importer_parity.py target/debug/bui-media-cave pilot-media examples/pilot.json` — passed
