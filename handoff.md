# MediaCave handoff

Updated 2026-11-28. The workspace is `/Volumes/LazyRepos/BuiMediaCave`.
Commit `f330249da4deadf603e233a8775d93bed126d763` is on `main` and tagged `v0.5.0`.
The [GitHub release](https://github.com/ntmb-fb/MediaCave/releases/tag/v0.5.0) and Docker Hub image are published.
The `0.5.0` and `latest` tags both point to the verified Linux AMD64 digest
`sha256:d437148db4a1fda7c2d9cbbb0d0793f91675b74347a2d1a71ca397aa78ba8b07`.
The checkout also contains the user's untracked `AUDIT.md`.

## Delivered in 0.5.0

- Media Station X opens Home by default. It shows a featured title, Continue Watching, and eight Recently Added movies.
- Continue Watching uses the shared profile's saved progress for movies and episodes. New progress updates sort by playback time.
- The two Home rows show titles beneath the artwork. Home uses the native MSX menu, focus, and Back behavior.
- Title details show video resolution, codec, HDR when recognized, audio formats, and subtitle availability. Media info still lists individual tracks.
- MediaCave reads local backdrop files and can fetch and cache Jellyfin backdrops. Home uses the poster if a backdrop is unavailable.
- **Ask MediaCave** accepts text dictated by a device keyboard. Scan the on-screen QR code to ask from a phone linked to that TV.
- **Settings → Ask MediaCave** accepts an optional developer API key for OpenAI, Claude, Gemini, or DeepSeek. With a key, it sends questions and relevant catalog facts to the selected provider.
- The provider can call the existing read-only movie search, recommendation, and detail functions. **Ask again** carries the previous turns in the same session.
- Without a key, Ask MediaCave searches the local library. Select a match and use **Play** or **Resume** on the TV.

## Install and check on the devices

1. The user installs the Intel image, `ntmb/mediacave:0.5.0` or `ntmb/mediacave:latest`, from Docker Hub.
2. Reuse the existing named Docker volume mounted at `/state`. Keep the current read-only media mounts.
3. Reopen Media Station X. Confirm Home and resume an in-progress title on both the Shield and LG C1.
4. On each TV, open **Ask MediaCave**. Scan the QR code while the phone is on the same home network.
5. Dictate “Find Tron Legacy” on the phone. Submit it and check that the result appears on the TV that displayed the QR code.
6. Test the TV keyboard microphone on each device. The browser test verified the input page and return flow. Native dictation still needs a device test.
7. With the user's provider API key saved in Settings, send a catalog question and use **Ask again**. Provider tests used simulated replies.
8. If the user requests voice playback later, agree on what selects the movie and how to confirm playback. Version 0.5.0 starts playback from the TV controls.

Use the NAS web endpoints for checks. The user asked Codex to stop connecting to the NAS over SSH. The user manages the container install.
Keep API keys out of the chat, handoff, and test output.

## Code and verification

| File | Purpose |
| --- | --- |
| `src/home.rs` | MSX Home layout, recent movies, and shared playback progress |
| `src/details.rs` | Stream badges and detailed track information |
| `src/ask.rs` | Short-lived TV sessions, phone QR codes, local search, and result pages |
| `src/msx/ask-plugin.html` and `src/msx/ask.html` | MSX interaction and native text input |
| `src/assistant.rs` and `src/mcp.rs` | Provider requests and read-only catalog tool calls |
| `src/settings.html` and `src/settings.rs` | Provider setup and API-key status |
| `src/importer/jellyfin.rs`, `src/importer/films.rs`, and `src/cache.rs` | Jellyfin authentication and artwork caching |

Local formatting, Clippy, Rust tests, and playback, library, series, and importer tests passed.
The browser check used the MSX web renderer with synthetic movies. It verified Home, Details, Back, the eight captions, and the phone-to-TV QR path.
It also verified that the Shield result retains the VLC option and the settings page masks the stored key.

Run `cargo fmt --check`, `cargo clippy --offline --locked --all-targets -- -D warnings`, and `cargo test --offline --locked`.
Build a local binary with `cargo build --offline --locked`.
Then run `python3 tests/movie_browsing.py target/debug/bui-media-cave pilot-media examples/pilot.json`.
The GitHub release workflow runs `tests/verify-image.sh` on the Intel image.

## Existing compatibility details

- Continue to use MKV and MP4 direct playback, HTML5X for the main path, and VLC when selected on Shield.
- Keep the existing same-origin restrictions. Some native macOS clients send `Origin: null`. The official MSX HTTP Web Version Loader worked in the user's test.
- Jellyfin 12.4 requires the current MediaBrowser Authorization header by default. MediaCave uses that header from version 0.4.9.
- If posters are missing, confirm the Jellyfin URL and saved-key status in MediaCave Settings. The Jellyfin key and the AI provider key have different purposes.
