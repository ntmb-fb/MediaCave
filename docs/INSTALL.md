# Install BuiMediaCave

This guide shows how to install the server, set it up, and connect the TVs.
For how the server works inside, see [TECHNICAL.md](TECHNICAL.md).

## Install on a Synology NAS with Docker

The image is for Intel (`linux/amd64`) NAS models.

1. In Container Manager, download `ntmb/mediacave:latest`.
   To pin a release, download a version tag, such as `ntmb/mediacave:1.0.13`.
2. Create a standalone container. Keep the default execution command of the image.
3. Map local TCP port `8090` to container port `8090`.
4. Mount your media folders read-only. Use the paths in [Media folders](#media-folders).
5. Mount a Docker volume or host folder read/write at `/state`.
   This volume keeps your settings, catalog and resume database.
6. If the NAS address is not `192.168.8.26`, set `MEDIACAVE_BASE_URL` in **Environment**.
7. If your media reader group is not `65542`, set `PGID` to its numeric ID in **Environment**.
8. Stop the old container before you start a new one.
9. Open the base URL followed by `/settings`, for example `http://192.168.8.26:8090/settings`.

To update, download the new image and recreate the container with the same mounts.
Keep the same `/state` volume. Otherwise you lose the resume and watched history.

### Media folders

| Media source | Example NAS folder | Container mount (read-only) | Variable for another path |
| --- | --- | --- | --- |
| Movies | `/volume1/film` | `/film` | `MEDIACAVE_FILM_DIR` |
| TV shows | `/volume1/serie` | `/serie` | `MEDIACAVE_SERIES_DIR` |
| Photo albums | `/volume1/photo` | `/photo` | `MEDIACAVE_PHOTO_DIR` |
| Home videos | `/volume1/video/HomeVideos` | `/video/HomeVideos` | `MEDIACAVE_HOMEVIDEOS_DIR` |
| Miscellaneous videos | `/volume1/video/Misc` | `/video/Misc` | `MEDIACAVE_MISC_VIDEO_DIR` |

MediaCave finds each source at the listed container path.
If you use another container path, set the variable in the last column.

With the Docker CLI, add a mount like this before the image name:

```sh
--mount type=bind,src=/volume1/serie,dst=/serie,readonly
```

Use the real volume path of your share.

If an old container mounts only `/volume1/film/T` at `/film/T`, replace that mount.
Mount `/volume1/film` at `/film`. Each movie then keeps the same path relative to the library root.
You can remove the old `/media` and pilot catalog mounts.
First make sure that the movies from `/film` show in the library.
Removing a bind mount does not delete the source files on the NAS.

### User and group

The container launcher sets the service user before it starts MediaCave.

- The service runs as UID `10001`.
- Its primary group is `PGID`. The image default is `65542`.
- The launcher keeps the group of the state volume and the extra groups from Docker.
- If you set a non-root Docker user, Docker manages its groups.
  Add the reader group to that user.

### Environment variables

You can set these in container **Environment**.
They give defaults for a new `/state` volume.
Values that you already saved in `/settings` stay as they are.

| Variable | Use |
| --- | --- |
| `MEDIACAVE_BASE_URL` | The LAN URL that the TVs use. A `--base-url` option overrides it. |
| `PGID` | The numeric group that can read your media. |
| `MEDIACAVE_TMDB_API_KEY` | TMDB API key or Read Access Token. |
| `MEDIACAVE_OPENSUBTITLES_API_KEY` | OpenSubtitles API key. |
| `MEDIACAVE_SUBDL_API_KEY` | Subdl API key. |
| `MEDIACAVE_AI_PROVIDER` | Ask MediaCave provider: `openai`, `claude`, `gemini` or `deepseek`. |
| `MEDIACAVE_AI_MODEL` | Optional model ID. Leave empty for the provider default. |
| `MEDIACAVE_AI_API_KEY` | API key for the AI provider. |
| `MEDIACAVE_LG_DEVMODE_TOKEN` | LG Developer Mode session token. |
| `MEDIACAVE_LG_DEVMODE_ENABLED` | `true` or `false`. Renews the LG Developer Mode session. |
| `MEDIACAVE_SETTINGS_TOKEN` | Bearer token for the settings MCP connection. |
| `MEDIACAVE_SHIELD_SERIES_DIR` | The series folder as the Shield sees it, for VLC sidecar subtitles. |

If `/state` is not on persistent storage, `/settings` shows a warning.

## Install the Linux binary

1. Download the `linux-amd64` archive from the [GitHub releases](https://github.com/ntmb-fb/MediaCave/releases).
2. Check the archive with `sha256sum -c SHA256SUMS`.
3. Extract the archive.
4. Create the parent directory of the database on local storage.
5. Start the server. Replace `192.168.1.20` with the LAN address of the NAS.

   ```sh
   ./bui-media-cave serve \
     --listen 192.168.1.20:8090 \
     --base-url http://192.168.1.20:8090 \
     --media-dir /path/to/pilot-media \
     --catalog /path/to/pilot.json \
     --db /path/to/local-state/pilot.sqlite
   ```

Both TVs must reach the address.
Keep the database on the machine that runs the server. Media files can be on a mounted share.
Use this server only on a trusted home LAN. The TV routes have no login.

For a native install, also install FFmpeg (home video previews) and ImageMagick (photo previews).
Add the ImageMagick decoders for your photo formats.

## Set up TMDB and subtitle providers

1. Open `/settings` at the base URL.
2. Under **TMDB**, enter a TMDB API key or Read Access Token.
3. Select **Save TMDB**.
4. Optional: under **Subtitles**, enter an **OpenSubtitles API key**, a **Subdl API key**, or both.

To stop TMDB lookups, select **Disconnect**.
Anyone who can open `/settings` on your LAN can change the settings.

## Connect the TVs

MediaCave has two TV interfaces:

- **Bui's Media Cave** at `http://<nas>:8090/tv`. It runs in a browser or in a small launcher app.
- **Media Station X** at `http://<nas>:8090/msx/start.json`.

### LG C1 launcher

Install the launcher once with LG Developer Mode and webOS Dev Manager.
The files are in `launchers/webos/`. See [launchers/webos/README.md](../launchers/webos/README.md).

The LG Developer Mode session ends after some time.
To renew it every 24 hours, enable **LG Developer Mode Auto-Renew** in `/settings`.
Enter the session token of the TV.

### NVIDIA Shield launcher

The Android TV launcher is in `launchers/androidtv/`.
It can hand playback to VLC and keeps resume, watched state and next episode in sync.
See [launchers/androidtv/README.md](../launchers/androidtv/README.md).

### Media Station X

1. Install Media Station X from the store on each TV.
2. In Media Station X, open **Settings → Start Parameter → Setup**.
3. Enter the NAS address and port, such as `192.168.1.20:8090`.
   For HTTP, keep the HTTPS lock off.

Use Media Station X 0.1.160 or newer.

### Phones and tablets

On iPhone, iPad and Android tablets, add `/tv` to the Home Screen as a web app.

## Connect AI clients with MCP

MediaCave has two MCP connections:

- **Movie discovery** is read-only. It gives the tools `search_movies`, `recommend_movies` and `movie_details`.
  To find movies with an actor, a client sets the `actor` field of `search_movies` or `recommend_movies`.
- **Library settings** can read and save folder rules.

### Movie discovery

The client starts `bui-media-cave mcp` over SSH or locally.
Add this entry inside the `mcpServers` object of the client.
Replace the SSH host, binary path and database path.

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

- The SSH connection must work without a password prompt. Confirm the host key first.
- The SSH account must read the SQLite database and its WAL files.
- Keep the paths free of spaces.

If the client runs on the same computer as the server, set `command` to the binary path.
Set `args` to `["mcp", "--db", "/absolute/path/to/pilot.sqlite", "--profile", "household"]`.

If the server runs in Docker, use these `args`.
The SSH account must be able to run `docker exec`.

```json
["-T", "-o", "BatchMode=yes", "media@nas", "docker", "exec", "-i", "mediacave", "bui-media-cave", "mcp", "--db", "/state/pilot.sqlite", "--profile", "household"]
```

### Library settings

1. On the settings page, open **Set up folders with AI**.
2. Enter a private token and select **Save MCP token**.
3. Download the MCP bridge from the settings page.
   The release archive also has it as `examples/mediacave-settings-mcp.mjs`.
4. Add this entry inside the `mcpServers` object. Use Node.js 20 or newer.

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

5. Reload the client.

### Where to add the entry

- **Claude Desktop:** open **Settings → Developer → Edit Config**, add the entry, and restart the app.
  See the [Claude Desktop guide](https://modelcontextprotocol.io/docs/develop/connect-local-servers).
- **Antigravity (AGY):** add the entry to the MCP file of the workspace or the global config.
  Reload it from the MCP manager. See the [Antigravity MCP guide](https://antigravity.google/docs/mcp).
