# BuiMediaCave

BuiMediaCave is a Rust NAS prototype for Media Station X and read-only MCP.
It plays sample movies, shares one household profile, and shows photo albums.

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

Use the `linux/amd64` image from Docker Hub. Set `DOCKERHUB_NAME` to the Docker Hub account used for the release.
Copy your pilot catalog and sample media to the NAS.
Replace the paths and the IP address in this example with your own.

```sh
docker run -d --name mediacave --restart unless-stopped \
  -p 192.168.1.20:8090:8090 \
  --mount type=bind,src=/path/to/pilot-media,dst=/media,readonly \
  --mount type=bind,src=/path/to/pilot.json,dst=/config/pilot.json,readonly \
  --mount type=volume,src=mediacave-state,dst=/state \
  "$DOCKERHUB_NAME/mediacave:0.2.0" serve \
  --listen 0.0.0.0:8090 --base-url http://192.168.1.20:8090 \
  --media-dir /media --catalog /config/pilot.json --db /state/pilot.sqlite
```

The container runs as UID and GID `10001`. Give this user read access to the media and catalog.
Docker initializes the named volume with write access for this user.
The volume keeps the SQLite database and thumbnails when you replace the container.
If the Docker Hub repository is private, run `docker login` before starting the container.

## Automatically import the film share

To start with the T folder, add these options before the image name in the Docker command above.

```sh
--mount type=bind,src=/volume1/film/T,dst=/film/T,readonly \
--env MEDIACAVE_FILM_DIR=/film
```

Use the actual volume path for your Synology film share. Keep the existing pilot mounts and state volume.
To expand later, mount the whole share at `/film`. Keep each existing movie at the same path under `/film`.

MediaCave scans the mounted folders at startup and about every five minutes.
New movies appear in **Movies**, **Movies in VLC**, and **Movies in Kodi**.
The importer reads local movie NFO files and poster images when available.
It skips Synology metadata, extras folders, and files already mounted in the pilot.
The saved position follows the movie ID across scans and restarts.

MediaCave checks adjacent SRT and WebVTT files and embedded text tracks for Danish, English, and Vietnamese.
Name sidecars like `Movie (2020).da.srt`, `Movie (2020).en.sdh.srt`, or `Movie (2020).vi.vtt`.
Use UTF-8 or UTF-16 with a byte order mark. Matching files in a `Subs` or `Subtitles` folder also work.
The importer prefers a sidecar for each language and keeps separate forced and SDH choices when identified.
FFmpeg reads one movie at a time to prepare missing text tracks. The first pass can take several hours.
Movies with usable captions appear in **Movies with Subtitles** as the worker finishes them.
Image subtitles, untagged subtitles, and languages absent from local sources need a matching text sidecar.
Add a sidecar to the share for the next scan. The worker stores prepared subtitles beside the database in the state volume.

The Docker image includes Python, FFprobe, and FFmpeg. For a native install, make these commands available on the NAS.
Set `MEDIACAVE_FILM_DIR` to the film directory before starting the server to enable the importer.
The importer reads original movie files. Both TVs continue to stream those files through MediaCave.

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

## Check the two TVs

1. Install Media Station X from the store on each device.
2. Open **Settings → Start Parameter → Setup** in Media Station X.
3. Enter the NAS address and port, such as `192.168.1.20:8090`.
   Leave the HTTPS lock off for the HTTP example.
4. Play **Baseline** on each TV. Seek forward and check for picture and sound.
5. On the LG, open **Movies with Subtitles → Two Tracks**. Check the Soundbar+ audio.
   Press **OK**, open the subtitle icon, and select **English**. The first caption starts at 0:03.
   Use the updated sample catalog to make this menu available.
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

Use **Movies in VLC** or **Movies in Kodi** from the Media Station X menu.
Install the player you want on the Shield first. Use its audio and subtitle menus during playback.
**Two Tracks** contains Dolby Digital 5.1, DTS 5.1, and an embedded English subtitle track.

- **VLC.** Press **Back** to return to Media Station X and save your position.
- **Kodi.** Install the MediaCave Resume add-on once. It reads the shared position when playback starts.
  It saves progress during playback and when you stop or finish the movie.
  In Kodi, use **Stop** before switching back to Media Station X.

Download the Kodi add-on ZIP from the [MediaCave release](https://github.com/ntmb-fb/MediaCave/releases/tag/v0.1.3).

Copy the ZIP to a folder Kodi can read. In Kodi, open **Add-ons → Install from zip file** and select it.
Kodi may ask you to enable **Unknown sources** for the installation.

To check shared resume, stop **Two Tracks** in VLC or Kodi at 0:20.
Open it from **Movies with Subtitles** on the LG. It should resume near 0:20.
Stop on the LG and check that the Shield resumes from the new position.

The track menus use the original movie file. The LG subtitle player and VLC handoff load their scripts from Media Station X.
The standard **Movies** menu uses the built-in MSX player.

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

This pilot uses the sample catalog. Jellyfin import, media rewrites, and MCP playback and edits belong to later milestones.
