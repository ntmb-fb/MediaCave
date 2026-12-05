# How BuiMediaCave works

This document describes the server for developers and for advanced setups.
To install MediaCave, see [INSTALL.md](INSTALL.md).

## Overview

MediaCave is one Rust program, `bui-media-cave`. It uses Axum for HTTP and SQLite for state.

| Part | Path | Use |
| --- | --- | --- |
| Web TV interface | `/tv` | Full-screen interface for the LG, the Shield, browsers and phones. |
| Media Station X | `/msx/start.json` | Menus and playback actions for Media Station X. |
| Settings | `/settings` | Folder rules, API keys, display settings. No login. |
| Settings MCP | `/mcp/settings` | Library settings for AI clients. Needs a bearer token. |
| Movie MCP | `bui-media-cave mcp` | Read-only movie tools over stdio. |
| Media files | `/media/...` | Video, subtitles, posters and previews. |

The TVs always play the original files. MediaCave does not transcode video.

## Library import

The importer scans the mounted folders in background threads.
It runs at startup and on a schedule. The default interval is 30 minutes.
Change it in **Library settings → Performance**.

- Saved titles stay available during a scan.
- A completed scan removes titles that are no longer in the source.
- The importer skips Synology metadata, extras folders and files of the pilot catalog.
- A movie ID stays the same across scans and restarts. The saved position follows the ID.
- MediaCave records the date when it first imports a movie.
  For movies from before version 0.4.8, it uses the file modification time.

### Movie and show information

MediaCave reads local NFO files and local images first.
Local images include `poster.jpg`, `folder.jpg`, `-poster.jpg` and `fanart.jpg`.
TMDB fills the missing posters, backdrops and details.

When a user fetches TMDB information for one title, MediaCave pins that match.
For a pinned match, the TMDB poster and backdrop replace the local files.
If TMDB has no image, the local file stays.
Later scans keep the pinned match.

MediaCave caches TMDB results in SQLite. It downloads posters and backdrops when a client asks for them.
**Fetch info & posters now** clears the old misses and runs a full TMDB scan.

Posters and backdrops use `Cache-Control: private, no-cache`.
The client checks again on each load and gets `304 Not Modified` when nothing changed.
A changed poster then shows at once.

### Cast portraits

MediaCave keeps the first 10 cast names from TMDB and the TMDB path of each portrait.
It stores the paths in the `cast_photos` field of the movie metadata.
A cached TMDB result from an older version has no `cast_photos` field. The next scan fetches that movie again, one time.

The Details page loads each portrait from `/media/cast/{file}`.
MediaCave downloads the TMDB `w185` size (about 10 KB) on the first request and keeps it with the other artwork.
Portraits use `Cache-Control: private, max-age=86400`.
The page loads at most two portraits at a time, so the buttons react at once.
If a cast member has no portrait, the page shows the initials.

### TV shows

Use one folder per show, for example `Chuck/Season 01/Chuck - S01E01.m4v`.
MediaCave reads episode NFO files, `S01E02` file names and parts such as `1of6`.

## Subtitles

MediaCave looks for SRT and WebVTT files next to the video, for Danish, English and Vietnamese.
Files in a `Subs` or `Subtitles` folder also work.

- Name the files like `Movie (2020).da.srt`, `Movie (2020).en.sdh.srt` or `Movie (2020).vi.vtt`.
- Use UTF-8, or UTF-16 with a byte order mark.
- For episode subtitles with no language tag, MediaCave looks for common Danish, English or Vietnamese words.
  If this fails, add a language suffix such as `.da.srt`.

When a TV plays a title, MediaCave extracts one embedded SubRip track with FFmpeg.
The order is Danish, English, Vietnamese.
MediaCave stores the result as WebVTT in the state volume and serves it with the original video.
The **Fetch subtitles** button uses OpenSubtitles first and Subdl second.

## Media information and previews

MediaCave runs `ffprobe` when a user opens **Media info** or starts playback in the LG or Shield app.
The probe runs at low priority for up to 20 seconds. MediaCave caches the result in the `media_probe` table.

On the Shield, the probe also selects the player.
If the default audio track is `eac3`, `truehd`, `mlp` or `dts`, MediaCave plays the title in VLC.
In Media Station X, `/msx/play` waits at most 4 seconds for a probe that is not cached.
If the probe is late, the title plays in the built-in player, and the probe result is saved for the next play.
The `/tv` app sends `shield=true` to `/tv/api/prepare-subtitle`. MediaCave then skips the subtitle extraction for these titles.

The Docker image includes FFmpeg and ImageMagick.

- FFmpeg makes home video previews.
- ImageMagick makes photo previews.
- Each preview can take up to 60 seconds.
- Previews are stored in the state volume.

A background job checks the state volume every six hours.
It removes unused generated caches after 24 hours.

## Shared resume

All devices share one household profile.
Each movie and episode has one saved position.
If a user opens a title on another device, that device continues the progress.
A finished movie shows as watched and starts from the beginning the next time.

Media Station X uses [server actions](https://msx.benzac.de/wiki/index.php?title=Actions)
and [video triggers](https://msx.benzac.de/wiki/index.php?title=Extended_Properties) for shared resume.
The playback data needs Media Station X 0.1.160 or newer.
MediaCave serves pinned copies of the TVX and HTML5X player scripts.

## Pilot catalog

The pilot catalog is a JSON file with sample movies and photo albums.
Copy [examples/pilot.json](../examples/pilot.json) and change the entries.

- Paths are relative to `--media-dir`.
- Keep each movie ID the same across runs.
- Movie files can be MKV, MP4, M4V or WebM.
- Albums use JPEG or PNG files directly in the album folder.
- Optional movie fields are `year`, `runtime_minutes`, `overview`, `director`, `genres`, `cast` and `poster`.

For text subtitles, add one `subtitles` entry for each language:

```json
"subtitles": [
  { "language": "en", "label": "English", "file": "sample.en.srt" }
]
```

Use UTF-8 SRT or WebVTT files. MediaCave serves both as WebVTT.

## Build and test

You need Rust, a C compiler and FFmpeg with the `libx264` and `dca` encoders.

1. Make the sample media. The script stops if the folder already exists.

   ```sh
   sh examples/make-pilot-media.sh
   ```

2. Build the server.

   ```sh
   cargo build --release --locked
   ```

3. Start the server with the sample catalog.

   ```sh
   target/release/bui-media-cave serve \
     --media-dir pilot-media --catalog examples/pilot.json
   ```

4. Open `http://127.0.0.1:8090/msx/start.json`.
   The response shows the start object.

The server writes resume data to `pilot.sqlite` and photo previews to `pilot.thumbs`.

Run the checks:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

The integration tests are Python scripts in `tests/`. Run them against a debug build:

```sh
python3 tests/webui.py target/debug/bui-media-cave pilot-media examples/pilot.json
```

### Check the sample titles on the TVs

1. Play **Baseline** on each TV. Seek forward and check the picture and sound.
2. On the LG, play **Two Tracks**. Turn on the **English** subtitle. The first caption starts at 0:03.
3. Pause **Baseline** after 20 seconds. Open it on the other TV. It must start near the saved position.
4. Open **Photos → Test patterns** and start the slideshow.

**Two Tracks** has Dolby Digital 5.1, DTS 5.1 and an embedded English subtitle.

To compare memory use with Jellyfin, measure the idle process RSS, for example with `ps -o rss= -p PID`.
