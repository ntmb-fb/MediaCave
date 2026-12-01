# BuiMediaCave

BuiMediaCave is a small media server for a home NAS.
It plays your movies, TV shows, photos and home videos on an LG TV, an NVIDIA Shield, a browser or a phone.

## Features

- Plays the original files. No transcoding.
- One resume position for each title, shared by all devices.
- Movie and show information from local NFO files and TMDB.
- Subtitles in Danish, English and Vietnamese, from the file, a sidecar or a provider.
- A full-screen TV interface at `/tv`, and support for Media Station X.
- **Ask MediaCave**: search by voice or text, from the TV or a phone.
- Read-only MCP tools, so Claude Desktop and other AI clients can search the library.

## Quick start

1. Run the Docker image `ntmb/mediacave:latest` on an Intel NAS.
2. Map port `8090`. Mount your media folders read-only and a volume at `/state`.
3. Open `http://<nas>:8090/settings` and choose your folders.
4. Open `http://<nas>:8090/tv` on the TV.

For the full steps, see [docs/INSTALL.md](docs/INSTALL.md).

## Documentation

| Document | Content |
| --- | --- |
| [docs/INSTALL.md](docs/INSTALL.md) | Docker, Linux binary, environment variables, TV launchers, MCP clients. |
| [docs/USAGE.md](docs/USAGE.md) | Play, subtitles, TV shows, Ask MediaCave, photos, folder rules. |
| [docs/TECHNICAL.md](docs/TECHNICAL.md) | Import, TMDB, subtitles, caches, shared resume, build and test. |

## Credits

- **Sino-Vietnamese (Hán Việt) dictionary:** built from Unicode Unihan readings,
  [`ryanphung/chinese-hanviet-cognates`](https://github.com/ryanphung/chinese-hanviet-cognates) (`inputs/phienam.txt`),
  and [`ph0ngp/hanviet-pinyin-wordlist`](https://github.com/ph0ngp/hanviet-pinyin-wordlist) (MIT License, Phong Phan).
