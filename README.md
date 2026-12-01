# BuiMediaCave

BuiMediaCave is a Rust NAS prototype for Media Station X with a read-only movie MCP server and optional library settings MCP tools.
It plays movies and TV episodes, shares one household profile, and shows photo albums.

## Run the sample catalog

1. Install Rust, a C compiler, and FFmpeg with the `libx264` and `dca` encoders.
2. Run these commands from the project directory.

   ```sh
   sh examples/make-pilot-media.sh
   cargo build --release --locked
   target/release/bui-media-cave serve \
     --media-dir pilot-media --catalog examples/pilot.json
   ```

3. Open `http://127.0.0.1:8090/msx/start.json` on the same computer.
   The response shows the BuiMediaCave start object.

The sample generator creates a new directory and stops if it already exists.
The server writes resume data to `pilot.sqlite` and photo thumbnails to `pilot.thumbs`.

## Run on an Intel NAS with Docker

### Synology Container Manager

1. Download `ntmb/mediacave:latest` for Intel Linux. To pin this release, download `ntmb/mediacave:1.0.7`.
2. Create a standalone container. Keep the image's default execution command.
3. Map local TCP port `8090` to container port `8090`.
4. Keep the default `MEDIACAVE_BASE_URL` of `http://192.168.8.26:8090`. For another NAS address, change it in **Environment**.
5. Keep the default `PGID` of `65542`. For another reader group, enter its numeric ID in **Environment**.
6. Mount your media folders read-only. Use the paths in the table below.
7. Mount your existing Docker volume read/write at `/state`. It contains your settings, catalog, and resume database.
8. Stop the previous container before starting its replacement. Open the base URL followed by `/settings`.

The container launcher sets the service identity before it starts MediaCave.
The service runs as UID `10001` and uses `PGID` as its primary group. The image sets the primary group to `65542` by default.
The launcher preserves the state volume group and supplementary groups supplied by Docker.
If you set a non-root Docker user explicitly, Docker manages its groups. Include the reader group in that user's groups.
An explicit `--base-url` takes precedence over `MEDIACAVE_BASE_URL`.
Mount a host folder or named volume at `/state` so all settings saved in `/settings` survive container recreation and image updates. (`/settings` displays a warning if `/state` is not on persistent storage.) You can also supply API keys and tokens in container **Environment** variables (useful as defaults for a fresh `/state` volume; values already saved in `/settings` are preserved):

- `MEDIACAVE_TMDB_API_KEY`: TMDB API key or Read Access Token
- `MEDIACAVE_OPENSUBTITLES_API_KEY`: OpenSubtitles API key
- `MEDIACAVE_SUBDL_API_KEY`: Subdl API key
- `MEDIACAVE_AI_PROVIDER`, `MEDIACAVE_AI_MODEL`, `MEDIACAVE_AI_API_KEY`: Ask MediaCave AI provider (`openai`, `claude`, `gemini`, `deepseek`), optional model ID, and API key
- `MEDIACAVE_LG_DEVMODE_TOKEN`, `MEDIACAVE_LG_DEVMODE_ENABLED`: LG Developer Mode session token and `true`/`false`
- `MEDIACAVE_SETTINGS_TOKEN`: Settings MCP bearer token

## Automatically import the film share

In Synology Container Manager, map the film share to `/film` with read-only access.
If you previously mapped only `/volume1/film/T` to `/film/T`, replace that mount with `/volume1/film` at `/film`.
This keeps each existing movie at the same path relative to the library root.
Keep the existing named volume at `/state` to retain resume and watched history.
With 0.4.1, a library that uses NAS imports can run without the optional pilot mounts.
To retire the samples, remove the `/media` and pilot catalog mounts from the container.
Check that movies from `/film` appear before deleting any sample copies.
Keep original media in the film share, including the T folder. Removing a bind mount leaves the source files on the NAS.

| Media source | Example NAS folder | Container mount (read-only) |
| --- | --- | --- |
| Movies | `/volume1/film` | `/film` |
| TV shows | `/volume1/serie` | `/serie` |
| Photo albums | `/volume1/photo` | `/photo` |
| Home videos | `/volume1/video/HomeVideos` | `/video/HomeVideos` |
| Miscellaneous videos | `/volume1/video/Misc` | `/video/Misc` |

MediaCave detects each source at the listed path. Set `MEDIACAVE_SERIES_DIR` if your series mount uses another path.
For different container paths, set `MEDIACAVE_FILM_DIR`, `MEDIACAVE_PHOTO_DIR`, `MEDIACAVE_HOMEVIDEOS_DIR`, or `MEDIACAVE_MISC_VIDEO_DIR`.

MediaCave scans the mounted folders at startup and on the schedule configured under **Library settings → Performance** (every 30 minutes by default).
Saved titles remain available during a rescan. A completed scan removes titles that disappeared from that source.
You can also tune the library rescan interval and preview worker concurrency in **Library settings → Performance** to keep NAS CPU and memory usage low.
MediaCave limits each home-video or photo preview to 60 seconds. It runs `ffprobe` when you open **Media info** or start playback in the LG or Shield app. The probe runs at low priority for up to 20 seconds. MediaCave caches the result in the state volume.
A background job checks the state volume every six hours. It removes unused generated caches after a 24-hour grace period.
Media Station X opens **Home**. Select **Resume** to continue the featured title.
**Continue Watching** includes movies and episodes with saved progress.
**Recently Added** shows the eight latest movies by import date.
The title details show subtitle badges when captions are available.
Select **Media info** to see the file, container, size, video resolution and codec, audio tracks, and embedded and sidecar subtitle tracks.

In the LG and Shield apps, **Play** prepares an embedded SRT subtitle in Danish, English, then Vietnamese order. MediaCave caches it as WebVTT and plays the original video.
If there is no usable embedded SRT, MediaCave can use a saved subtitle or search a configured provider.
On Shield, MediaCave opens VLC for matching image subtitles when it has no prepared SRT. It also opens VLC if the built-in player reports a playback error.

In Home shelves, the movie list, or search results, select a poster or title to start or resume playback. Select **Details** to open the title information.
In the MediaCave player, select **Subtitles** or **Audio** to see the available tracks. The menu marks the active track. To turn subtitles off, select **Off**.
If a movie or TV show has wrong TMDB metadata, open its details or show page and select **Change TMDB info** (or **Fetch TMDB info**) to search TMDB by title, year, or TMDB ID and save the correct match.
On iPhone, iPad, and Android tablets, you can add `/tv` to your Home Screen as a web app (PWA). On iPhone and iPad, use **Play in nPlayer** to open videos directly in nPlayer.
Display scaling in **Settings** supports LG TV, NVIDIA Shield, Web browser, and PWA / Phone & Tablet separately, down to 25%.
Original titles are shown for all languages, with Hán-Việt readings for Chinese, Romaji for Japanese, and Revised Romanization for Korean.

On the LG or Shield, select **Ask MediaCave**, then **Speak or type**.
Select the microphone on the TV keyboard if it is available. Speak a movie title or type it.
Select **Search**, then return to Media Station X to see the results.
To ask from your phone, scan the QR code on the TV and open the link.
Dictate or type the question on the phone and select **Search**. The answer appears on the TV.
You can also try “Find an unwatched thriller under two hours.”
MediaCave uses the text from the TV keyboard to search the catalog on your NAS.

For open-ended questions, open **Library settings → Ask MediaCave**.
Select OpenAI, Claude, Gemini, or DeepSeek. Enter a developer API key and select **Save AI settings**.
Leave **Model ID** empty to use the provider default.
The selected provider receives your questions and relevant movie facts when you use Ask MediaCave.
Select **Ask again** on a result page to keep the conversation going.
Select **Local search** and save the settings to remove the API key.

New movies appear in **Movies** and **Movies in VLC**.
Select **Sort movies** to sort by title, release year, or date added in either direction.
On a poster page, press the Media Station X menu button to find **Sort movies**.
Under **Items per page** in **Library settings**, choose 4, 8, or 12 for each media section.
Select **Save display**, then reopen the media section to apply the layout.
If a list contains more than 120 movies, select a range to browse it.
Movies with an unknown release year appear last in both year orders.
MediaCave records the date when it first imports a movie.
For movies indexed before version 0.4.8, it uses the media file’s modification time as an estimate.
The importer reads local movie NFO files and poster images when available.
It skips Synology metadata, extras folders, and files already mounted in the pilot.
The saved position follows the movie ID across scans and restarts.

MediaCave checks adjacent SRT and WebVTT files for Danish, English, and Vietnamese.
Name sidecars like `Movie (2020).da.srt`, `Movie (2020).en.sdh.srt`, or `Movie (2020).vi.vtt`.
Use UTF-8 or UTF-16 with a byte order mark. Matching files in a `Subs` or `Subtitles` folder also work.
MediaCave stores prepared subtitles beside the database in the state volume without running FFmpeg or FFprobe on your movies or TV episodes.
If a movie has no subtitles yet, open its Details page on the TV and select **Fetch subtitles** to search OpenSubtitles (primary) and Subdl (fallback) for Danish, Vietnamese, and English on demand.

The Rust server runs the folder scanner in background threads. The Docker image includes FFmpeg (used only for Home video thumbnails) and ImageMagick (used for photo thumbnails). For a native install, provide these tools and the ImageMagick decoders for your photo formats.
For a mount at a different path, set `MEDIACAVE_FILM_DIR` to that directory.
The importer reads original movie files. Both TVs continue to stream those files through MediaCave.

## Fill missing posters and metadata with TMDB

1. Open `/settings` at the MediaCave base URL.
2. Under **TMDB**, enter a TMDB API key or Read Access Token.
3. Select **Save TMDB**. MediaCave matches movies and TV shows locally, caches metadata in SQLite, and downloads requested posters and backdrops on demand.
   Select **Fetch info & posters now** to clear past misses and run a full TMDB scan immediately, or select **Fetch TMDB info** on any Movie or TV Show details screen (in `/tv` or Media Station X) to fetch that title right away.
   To stop TMDB lookups, select **Disconnect**.
4. Under **Subtitles**, optionally enter an **OpenSubtitles API key** and/or **Subdl API key** for the manual **Fetch subtitles** button on Movie Details.

MediaCave reads local NFO fields and local images (`poster.jpg`, `folder.jpg`, `-poster.jpg`, `fanart.jpg`, etc.) first, then fills missing posters, backdrops, and details from TMDB.
The TVs stream the original files from MediaCave.

## Browse photos and home videos

Open **Photos → Photo folders** to browse the albums. Photos can include JPEG, PNG, HEIC, HEIF, TIFF, MOV and MP4.
Select a clip for direct playback, or select **Play slideshow** for still images.
MediaCave generates previews on demand and stores them in the state volume.
The default settings skip `AstroInbox` and `PhotoInbox`. They include files directly in `Astro` and everything under `Astro/Stacked`.
Open **Home videos** for the HomeVideos and Misc folders. Each clip has a household resume position. Playback depends on the TV or VLC’s support for the original format.

## Choose folders in MediaCave

Open `/settings` at the server's configured base URL. Anyone who can reach this page on your LAN can change the settings.

1. Choose a media source. **Select all** includes all current and future subfolders and clears folder exceptions for that source.
   **Clear selection** lets you start with an empty selection. Open folders to include or exclude individual branches.
2. To restrict the selection further, enter a regular expression (Rust regex syntax). For example, `^(Trip|Family)(/|$)` includes files under Trip and Family.
   The expression matches the full relative path of the containing folder. Use `^\.$` to match only the source root.
3. Select **Save selection**. The importer applies the change automatically. Folder choices persist in the state volume.
   To make a new NAS share available, mount it in Container Manager first.

### Configure folders with Claude Desktop or AGY

On the settings page, open **Set up folders with AI**. Enter a private token and select **Save MCP token**.
If you used `MEDIACAVE_SETTINGS_TOKEN` in 0.4.0, MediaCave imports it for existing MCP clients.
Download the MCP bridge from the settings page or use `examples/mediacave-settings-mcp.mjs` in the release archive.
Add this entry inside the client's `mcpServers` object. Use the absolute paths to Node.js 20 or newer and the downloaded bridge on your computer.
Set the URL to your MediaCave base URL followed by `/mcp/settings`.

```json
{
  "mediacave-settings": {
    "command": "/absolute/path/to/node",
    "args": ["/absolute/path/to/mediacave-settings-mcp.mjs"],
    "env": {
      "MEDIACAVE_SETTINGS_URL": "http://192.168.8.26:8090/mcp/settings",
      "MEDIACAVE_SETTINGS_TOKEN": "your-private-settings-token"
    }
  }
}
```

Reload the client. Try “Show my current photo folder rules” or “Include Trip and its subfolders, preserve my other rules, and save.”
The settings connection can list sources, preview subfolder choices, and save a source's import rules.
The separate movie discovery connection below uses a read-only database connection.

## View title and media information

Select a movie or episode to open its details on either TV.
The page shows the available poster, plot, cast, director, genres, and runtime.
Choose **Play** or **Resume** to start playback.
Choose **Mark watched** or **Mark unwatched** to set the household status and clear the saved position.
Use the same control on a show or season to update all its imported episodes.
Open **Media info** to see the container, resolution, video codec, audio tracks, subtitles, and default track flags.
Select a TV show to read its overview, then choose **Seasons** to browse its episodes.

## Watch TV shows

Mount the series share read-only at `/serie`. For the Docker CLI, use the following option before the image name.

```sh
--mount type=bind,src=/volume1/serie,dst=/serie,readonly
```

Use the actual NAS volume path for your share.
Use one folder per show, for example `Chuck/Season 01/Chuck - S01E01.m4v`.
MediaCave reads episode NFO files, `S01E02` filenames, and numbered parts such as `1of6`.
It checks untagged episode subtitles for common Danish, English, or Vietnamese words.
Use a language suffix such as `.da.srt` when MediaCave cannot identify the language.

Open **TV Shows**, choose a show and season, then select an episode.
Both TVs play the original file in HTML5X. Press **OK**, then open the track options to choose **Audio Track** or **Subtitles**.
HTML5X lists the audio tracks that the device exposes. MediaCave supplies the prepared text subtitles.
In Media Station X on Shield, choose the VLC playback option to use VLC's track menus.
For adjacent subtitle files in VLC, mount the NAS share in Shield storage settings.
Set `MEDIACAVE_SHIELD_SERIES_DIR` to the series directory as it appears on the Shield, such as `/storage/MyNAS/serie`.
Give VLC permission to read that directory. Open the episode options in Media Station X to choose a sidecar language.
VLC streams the original video over HTTP and opens the selected subtitle from the mounted share.

Press **Back** to save the position and return to the list.
When an episode finishes, MediaCave plays the next available episode in the same show.
Autoplay continues across numbered seasons and stops after the last episode. Specials play in their own sequence.
Both TVs use the same household position for each episode.

## Run the Linux binary

Download the `linux-amd64` archive from the [GitHub release](https://github.com/ntmb-fb/MediaCave/releases).
Check the archive with `sha256sum -c SHA256SUMS` before you extract it.
Copy the sample catalog and media to the NAS, or make a catalog for your own samples.

Set `--listen` and `--base-url` to the NAS LAN address.
Replace `192.168.1.20` with that address.
Both TVs must be able to reach the address.

```sh
./bui-media-cave serve \
  --listen 192.168.1.20:8090 \
  --base-url http://192.168.1.20:8090 \
  --media-dir /path/to/pilot-media \
  --catalog /path/to/pilot.json \
  --db /path/to/local-state/pilot.sqlite
```

Create the database's parent directory first.
Keep the database on local storage on the machine that runs the server.
The movie and photo files can be on a mounted share.
Use this listener on your trusted home LAN. Its TV routes have no login.

The catalog lists sample movies and album directories.
Copy [the example catalog](examples/pilot.json) and change its entries.
Use paths relative to `--media-dir`. Keep each movie ID stable across runs.
Movie files can be MKV, MP4, M4V, or WebM.
Albums use JPEG or PNG files directly inside the album directory.
Optional movie fields include `year`, `runtime_minutes`, `overview`, `director`, `genres`, `cast`, and `poster`.
For selectable text subtitles on the LG, add `subtitles` to the movie entry.
Use one entry per language. Each file path is relative to `--media-dir`.

```json
"subtitles": [
  { "language": "en", "label": "English", "file": "sample.en.srt" }
]
```

Use UTF-8 SRT or WebVTT files. MediaCave serves both as WebVTT.

## Use the **Bui’s Media Cave** `/tv` Cinema Web UI and thin TV launchers

In addition to Media Station X (`/msx/start.json`), MediaCave serves a custom full-screen 10-foot interface (**Bui’s Media Cave**) at `http://<nas>:8090/tv`:

- Full-bleed hero artwork, *Continue Watching* / *Recently Added* / genre carousels, quick movie search & sorting, TV show season/episode views, photo slideshow lightbox, **Ask Bui’s Media Cave** (with voice + phone QR), and the manual **Fetch subtitles** (`da`/`vi`/`en`) button.
- Plays directly in any browser or wraps in a one-time zero-rooting thin launcher so future UI updates come straight from your NAS:
  - **LG C1 (`launchers/webos/`):** Install once via LG Developer Mode + webOS Dev Manager (`icon.png`, `largeIcon.png`, `appinfo.json`, `index.html`). Plays natively in LG hardware `<video>` with WebVTT subtitles and shared resume. Enable **LG Developer Mode Auto-Renew** in `/settings` (with your TV's Dev Mode session token) so MediaCave renews the LG session every 24 hours automatically. See [launchers/webos/README.md](launchers/webos/README.md).
  - **NVIDIA Shield (`launchers/androidtv/`):** Thin Android TV WebView app that bridges playback directly to **VLC** with full resume/watched/next-episode sync and native Shield voice mic input. See [launchers/androidtv/README.md](launchers/androidtv/README.md).

## Check the two TVs

1. Install Media Station X from the store on each device.
2. Open **Settings → Start Parameter → Setup** in Media Station X.
3. Enter the NAS address and port, such as `192.168.1.20:8090`.
   Leave the HTTPS lock off for the HTTP example.
4. Play **Baseline** on each TV. Seek forward and check for picture and sound.
5. On the LG, open **Movies → Two Tracks → Play**. Check the Soundbar+ audio.
   Press **OK**, open track options, choose **Subtitles**, and select **English**. The first caption starts at 0:03.
6. Pause **Baseline** after 20 seconds. Return to the catalog and open it on the other TV.
   Confirm that it starts near the saved position.
   Repeat in the other direction.
7. Open **Photos → Test patterns**. Open a photo and start the slideshow.

The server uses [Media Station X server actions](https://msx.benzac.de/wiki/index.php?title=Actions)
and [video triggers](https://msx.benzac.de/wiki/index.php?title=Extended_Properties) for shared resume.
Use an up-to-date Media Station X client. The current playback payload requires version 0.1.160 or newer.
A completed movie appears as watched and starts from the beginning on the next play.
The client controls which audio and embedded subtitle tracks it can select.
Opening the same movie on another device transfers progress tracking to that device.

## Select tracks on the Shield

To use VLC, install it on the Shield. Choose **Play in VLC** on a title or open **Movies in VLC**.
Use VLC's audio and subtitle menus during playback.
**Two Tracks** contains Dolby Digital 5.1, DTS 5.1, and an embedded English subtitle track.

Press **Back** to return to Media Station X and save your position.
To check shared resume, play **Two Tracks** in VLC and press **Back** at 0:20.
Open it from **Movies** on the LG. It should resume near 0:20.
Stop on the LG and check that the Shield resumes from the new position.

The track menus use the original movie file. MediaCave serves the pinned TVX and HTML5X scripts from the NAS.
The **Movies** and **TV Shows** menus use HTML5X for the main Play action.

On the NAS, compare the idle process RSS with Jellyfin using the same measurement, for example
`ps -o rss= -p PID` where the NAS supports that command.

## Connect Claude Desktop and AGY

Both clients use the same local stdio transport.
If the server runs on the NAS, configure SSH key access first.
The following entry belongs inside the client's `mcpServers` object.
Replace the SSH host, binary path, and database path.

```json
{
  "bui-media-cave": {
    "command": "/usr/bin/ssh",
    "args": [
      "-T", "-o", "BatchMode=yes",
      "media@nas",
      "/absolute/path/to/bui-media-cave", "mcp",
      "--db", "/absolute/path/to/pilot.sqlite",
      "--profile", "household"
    ]
  }
}
```

Use an SSH connection that can run without a password prompt.
Confirm the NAS host key first with your normal SSH client.
The SSH account needs permission to read the SQLite database and its live WAL files.
Running under the same account as the pilot is the simplest setup.
Keep the executable and database paths free of spaces in this SSH example.

If the client runs on the same computer as the prototype, set `command` to the absolute binary path.
Set `args` to `["mcp", "--db", "/absolute/path/to/pilot.sqlite", "--profile", "household"]`.

If the NAS uses Docker, use the SSH configuration with these `args` instead.
The SSH account must be able to run `docker exec` on the NAS.

```json
["-T", "-o", "BatchMode=yes", "media@nas", "docker", "exec", "-i", "mediacave", "bui-media-cave", "mcp", "--db", "/state/pilot.sqlite", "--profile", "household"]
```

- **Claude Desktop.** Open **Settings → Developer → Edit Config**. Add the entry and restart Claude Desktop. [Claude Desktop guide](https://modelcontextprotocol.io/docs/develop/connect-local-servers)
- **AGY.** Add the entry to the MCP configuration file for your workspace or to your global config. Reload it from the MCP manager. [Antigravity MCP guide](https://antigravity.google/docs/mcp)

Try “Find Baseline and tell me how far I watched” or “Suggest an unwatched movie under 90 minutes.”
MCP uses the profile supplied to the command. Its SQLite connection opens read-only.
The available tools are `search_movies`, `recommend_movies`, and `movie_details`.

## Credits

- **Sino-Vietnamese (Hán Việt) dictionary:** Built from Unicode Unihan readings, [`ryanphung/chinese-hanviet-cognates`](https://github.com/ryanphung/chinese-hanviet-cognates) (`inputs/phienam.txt`), and [`ph0ngp/hanviet-pinyin-wordlist`](https://github.com/ph0ngp/hanviet-pinyin-wordlist) (MIT License, Phong Phan).
