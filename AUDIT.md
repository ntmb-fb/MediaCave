# Repository Audit: `ntmb-fb/MediaCave` (`v0.4.0` / `9494871`)

**Scope & Baseline**
- Audited all tracked source, config, workflow, addon, and test files at `HEAD` (`9494871`, `v0.4.0`).
- **Noted:** The legacy Python importer (`src/import_films.py`) has been removed and replaced by the in-process Rust importer under `src/importer/` (verified by `Dockerfile` and the `! command -v python3` check in [.github/workflows/release.yml](.github/workflows/release.yml#L72)). Python remains only in the integration test harness (`tests/*.py`, where [tests/importer_parity.py](tests/importer_parity.py#L20-L38) fetches historical commit `77a8cbc` solely as a regression reference) and the legacy Kodi addon under `addons/`.
- **Local checks:** `cargo test` passes (`2/2` unit tests in [src/importer/policy.rs](src/importer/policy.rs#L214-L245)) and `cargo clippy --all-targets` passes with zero warnings on `rustc 1.100.0`.

---

## High-Severity Findings

1. **Blocking SQLite + filesystem I/O on a single-threaded Tokio runtime**
   - **Where:** [src/main.rs](src/main.rs#L46), [src/tv.rs](src/tv.rs#L43), [src/tv.rs](src/tv.rs#L720-L762), plus every handler locking `app.db` ([src/details.rs](src/details.rs#L48), [src/personal.rs](src/personal.rs#L78), [src/series.rs](src/series.rs#L57), [src/tv.rs](src/tv.rs#L293)).
   - **Impact:** The HTTP server runs on `#[tokio::main(flavor = "current_thread")]` while holding a synchronous `std::sync::Mutex<rusqlite::Connection>` with a 2 s `busy_timeout` directly inside `async` handlers, and calling blocking `std::fs::canonicalize()` inside `movie_files()` on every media/range/poster/subtitle request. Whenever any of the 3 background OS importer threads (`import-film`, `import-series`, `import-albums`) or `settings` writes to SQLite—or when NAS disks spin up during `canonicalize()`—the **entire single-threaded reactor stalls**, blocking active video streaming and all concurrent HTTP requests. Additionally, `.lock().unwrap()` / `.expect(...)` will permanently poison `app.db` if any handler panics while holding the lock.

2. **ImageMagick filename metacharacter / globbing issues and missing resource limits**
   - **Where:** [src/personal.rs](src/personal.rs#L271-L291)
   - **Impact:** Photo previews invoke `magick` with `&format!("{decoder}:{}[0]", path.display())`. ImageMagick interprets `[...]`, `*`, and `?` in input arguments as read modifiers or filename globs, so NAS photos or parent folders containing brackets or wildcards (e.g. `Trip [2024]/IMG_001.jpg`) can fail to render or match unintended files. Furthermore, only `-limit thread 1` is passed—no memory/map/disk/time limits—so a malformed or huge TIFF/HEIC/PNG can trigger an OOM or hang.

3. **Unbounded / timeout-less subprocesses can wedge shared concurrency slots**
   - **Where:** [src/personal.rs](src/personal.rs#L23), [src/personal.rs](src/personal.rs#L209-L292), [src/tv.rs](src/tv.rs#L839-L844), [src/importer/subtitles.rs](src/importer/subtitles.rs#L187-L228), [src/details.rs](src/details.rs#L248-L257)
   - **Impact:**
     - `personal::preview` runs `ffmpeg` and `magick` with **no timeout** while holding permits from `static CONVERSIONS: Semaphore = Semaphore::const_new(2)`. Because `tv::poster_file` reuses `personal::cached_jpeg`, two hung preview conversions permanently block **all** photo/clip previews **and** Jellyfin poster downloads.
     - `subtitles::prepare` enforces a 120 s timeout on `ffprobe`, but **no timeout on `ffmpeg`** while holding the process-wide `EXTRACTOR` mutex ([src/importer/films.rs](src/importer/films.rs#L127)). One corrupt MKV can stall subtitle extraction for both movies and TV shows indefinitely.
     - `details::media_info` spawns `ffprobe` per request via `spawn_blocking` with no concurrency semaphore and no timeout.

4. **CORS `Origin: null` exposes unauthenticated LAN media & state to untrusted websites**
   - **Where:** [src/tv.rs](src/tv.rs#L166-L177)
   - **Impact:** `AllowOrigin::list` explicitly allows `Origin: null` with `GET`, `HEAD`, and `POST`. Any website visited on the same LAN can create a sandboxed `<iframe sandbox="allow-scripts">` (which sends `Origin: null` and the real `Host` header, passing `guard_host`) to read private photos (`/msx/folders/photo`, `/media/album-preview/...`), movie metadata, and mutate playback/watched state (`/msx/watched/...`, `/msx/play/...`), depending on browser Private Network Access enforcement. (Note: `/settings/*` and `/mcp/settings` are safely excluded from this CORS layer at [src/tv.rs](src/tv.rs#L218-L219) and enforce Bearer auth + exact `Origin == app.base`.)

---

## Medium-Severity Findings

5. **Server startup wipes imported catalog tables (`movies`, `shows`, `film_assets`)**
   - **Where:** [src/catalog.rs](src/catalog.rs#L314-L316)
   - **Impact:** Every restart executes `DELETE FROM shows; DELETE FROM film_assets; DELETE FROM movies;` before background importers rescan. On large NAS shares, TV clients and the read-only `bui-media-cave mcp` server see only the pilot fixtures until the full scan finishes; if the first scan fails partway (`complete == false`), the catalog remains incomplete.
   - **Related:** `shows` is never pruned during live rescans ([src/importer/films.rs](src/importer/films.rs#L108-L110) only deletes from `movies` and `film_assets`), leaving stale `shows` rows accessible at `/msx/show/{id}/details` and `/media/show-poster/{id}` until restart.

6. **No cache garbage collection in `/state`**
   - **Where:** [src/importer/subtitles.rs](src/importer/subtitles.rs#L229-L241), [src/personal.rs](src/personal.rs#L243), [src/importer/jellyfin.rs](src/importer/jellyfin.rs#L148-L151), [src/catalog.rs](src/catalog.rs#L201-L229)
   - **Impact:** Subtitle extractions always create a new `{id}-{uuid}` directory without removing superseded or deleted entries; photo/clip previews (`{id}-{stamp}-{w}.jpg`) and Jellyfin posters/catalog JSON files are never pruned on modification, deletion, or folder exclusion. Over time `/state` grows monotonically.

7. **Single non-UTF-8 embedded subtitle aborts all subtitles for the file**
   - **Where:** [src/importer/subtitles.rs](src/importer/subtitles.rs#L231-L238)
   - **Impact:** `fs::read_to_string(&path)?` propagates UTF-8 decoding errors out of `prepare()`. If `ffmpeg` extracts a legacy non-UTF-8 embedded track alongside valid sidecars or other languages, the entire movie's subtitle extraction fails and loops on 1-hour retries indefinitely instead of skipping the bad track.

8. **Remote third-party scripts loaded without SRI on MediaCave's origin**
   - **Where:** [src/msx/html5x.html](src/msx/html5x.html#L11-L12), [src/msx/vlc.html](src/msx/vlc.html#L7)
   - **Impact:** Both player pages execute unpinned remote JS from `https://msx.benzac.de/...` without `integrity="..."`. A compromise of `msx.benzac.de` gains same-origin JS execution on MediaCave, and any internet outage breaks local LAN playback on both TVs.

9. **SQLite query/transaction inefficiencies on large personal libraries**
   - **Where:** [src/importer/albums.rs](src/importer/albums.rs#L26), [src/importer/albums.rs](src/importer/albums.rs#L95-L103), [src/importer/films.rs](src/importer/films.rs#L308-L315), [src/catalog.rs](src/catalog.rs#L293-L300)
   - **Impact:**
     - `CREATE TEMP TABLE stage AS SELECT * FROM personal WHERE 0` does not copy `NOT NULL` constraints in SQLite, making `DELETE FROM personal WHERE source=? AND id NOT IN (SELECT id FROM stage)` vulnerable to SQL `NOT IN` NULL-check overhead; `personal` also lacks an index on `source` (`NOT EXISTS` + an index on `personal(source)` fixes both).
     - `films.rs` commits a separate `IMMEDIATE` transaction per video file (without `PRAGMA synchronous = NORMAL`), causing one `fsync` per imported file during initial scans.
     - `start_personal` ([src/importer.rs](src/importer.rs#L163-L183)) lacks the `flock` lock file that `start()` uses for `film`/`series`.

10. **Settings UI / API edge cases**
    - **Where:** [src/settings.rs](src/settings.rs#L59), [src/importer/policy.rs](src/importer/policy.rs#L165), [src/importer/policy.rs](src/importer/policy.rs#L176-L179), [src/importer/policy.rs](src/importer/policy.rs#L208), [src/settings.html](src/settings.html#L36), [src/settings.html](src/settings.html#L59-L62)
    - **Impact:**
      - Token verification uses `s == token` rather than constant-time comparison.
      - `policy.rs:208` computes `"mixed"` as `rules.keys().any(|s| s.starts_with(&prefix))` without checking whether child rules actually differ from the parent's effective state; toggling a child folder off and back on leaves the parent permanently indeterminate, and `settings.html:36` (`JSON.stringify` equality) is sensitive to JS object key insertion order.
      - Omitting or passing a non-integer `revision` to `set_library_folders` returns `409 Conflict` instead of `400 Bad Request`; passing `"path": null` to `browse_library_folders` fails validation with `"Use a relative folder path."`.

11. **CI runs only on release tags and ships an orphaned Kodi addon**
    - **Where:** [.github/workflows/release.yml](.github/workflows/release.yml#L3-L6), [.github/workflows/release.yml](.github/workflows/release.yml#L20), [.github/workflows/release.yml](.github/workflows/release.yml#L99-L103), [addons/service.mediacave/service.py](addons/service.mediacave/service.py#L44-L57)
    - **Impact:**
      - No CI workflow runs on pushes to `main` or PRs; regressions are only detected after tagging `v*`.
      - `actions/checkout@v7` is referenced by mutable tag rather than commit SHA in a workflow holding `contents: write` and `DOCKERHUB_TOKEN`.
      - `service.mediacave-0.1.0.zip` is still built and attached to every GitHub Release even though server-side Kodi handoff (`mediacave_session` / `mediacave_resume`) was removed in `9fa1347`—making `Playback.from_url()` always return `None`.

---

## Low-Severity & Hygiene Findings

- **SRT-to-VTT strict timestamp check ([src/tv.rs](src/tv.rs#L804-L816)):** Only converts cues whose start timestamp is strictly 12 bytes (`HH:MM:SS,mmm`). Real-world SRTs with single-digit hours (`0:00:03,000`) or extra whitespace are passed through with commas intact, breaking WebVTT parsing.
- **Unreadable `Subs/` directory aborts entire parent folder scan ([src/importer/films.rs](src/importer/films.rs#L195-L205)):** `fs::read_dir(path)?` inside the `Subs`/`Subtitles` loop bubbles out and skips all videos in the parent folder; on case-insensitive filesystems `"Subs"` and `"subs"` read the same directory twice.
- **NFO parsing quirks ([src/importer/metadata.rs](src/importer/metadata.rs#L14-L56)):** `<runtime>120 min</runtime>` is dropped because `number()` requires all ASCII digits; only the first `<director>` element is read; undeclared Latin-1 NFOs return `None` instead of falling back to Windows-1252 like subtitles do.
- **Episode watched state if `trigger:complete` doesn't fire ([src/tv.rs](src/tv.rs#L692)):** `!is_episode(&db, &id)?` prevents `/msx/progress` from marking episodes watched (to avoid clearing `session` before `/msx/complete`), which means any client hitting `/msx/progress` with `ended: true` (without `/msx/complete`) leaves the episode unwatched at full duration.
- **Resume timestamp formatting over 1 hour ([src/tv.rs](src/tv.rs#L341-L343)):** `playback_footer` formats `5405s` as `Resume at 90:05` instead of `1:30:05` (unlike `details::media_info`).
- **Host header check with explicit default ports ([src/tv.rs](src/tv.rs#L231-L238)):** Passing `--base-url http://host:80` or `https://host:443` fails browser requests with `421 Misdirected Request` because browsers strip default ports from `Host`.
- **Minor README & `.gitignore` drift:** [README.md](README.md#L62) states `/film` is auto-detected, while [README.md](README.md#L81) says `MEDIACAVE_FILM_DIR` must be set to enable the importer. [.gitignore](.gitignore) omits `.ruff_cache/`, `examples/pilot-media/`, `pilot.subtitles/`, `pilot.previews/`, and `pilot.artwork/`.
- **Test coverage gaps:** Only 2 Rust unit tests exist; the read-only movie MCP tools (`search_movies`, `recommend_movies`, `movie_details`) are only smoke-tested via `tools/list` in CI, and negative paths (host mismatch, malformed UTF-8 embedded subs, bracketed photo filenames) are untested.

---

## Strengths Worth Preserving

- **Clean security fundamentals:** Non-root static musl Alpine container (`USER 10001:10001`), `--locked` builds, `guard_host` DNS-rebinding protection, strict path canonicalization + symlink rejection in `personal.rs` and `policy.rs`, XSS-safe DOM manipulation in `settings.html`, `redirect: 'error'` + 30 s timeout in [examples/mediacave-settings-mcp.mjs](examples/mediacave-settings-mcp.mjs#L22-L23), and Jellyfin client hardening (`max_redirects(0)`, body size caps, 10 s timeout, JPEG magic-byte verification).
- **Strong end-to-end verification:** The Python integration suites (`import_playback.py`, `series_playback.py`, `library_import.py`, and the v0.3.2→v0.4.0 `importer_parity.py`) thoroughly verify upgrade compatibility, resume persistence, subtitle delivery, and folder policy semantics.

---

## Suggested Priority Order if Addressing Findings

1. **Runtime & subprocess safety:** Switch Tokio to multi-thread (or move DB/FS ops to `spawn_blocking` / a dedicated DB worker), add timeouts + concurrency bounds to `magick`/`ffmpeg`/`ffprobe` (and separate Jellyfin poster downloads from the preview semaphore), and pass ImageMagick inputs safely (e.g. via stdin/temp symlink or `--` / escaping `[`/`*`/`?`) with `-limit memory`/`map`/`disk`/`time`.
2. **CORS & frontend hardening:** Evaluate removing `Origin: null` if MSX clients send their actual origin (or restricting it to read-only routes if required), and consider self-hosting or pinning `tvx-plugin.min.js` / `html5x.js`.
3. **Catalog & storage lifecycle:** Preserve imported rows across restarts (reconciling via scan instead of wiping in `open_pilot`), prune stale `shows` rows, add GC for orphaned subtitle/preview/artwork cache files, and handle non-UTF-8 extracted subtitle tracks per-track rather than failing the whole file.
4. **CI & cleanup:** Add a push/PR CI workflow (`cargo test`, `cargo clippy`, and `tests/*.py`), pin GitHub Actions by SHA, and either remove the dead `addons/service.mediacave` package or document its deprecation.
