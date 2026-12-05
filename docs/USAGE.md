# Use BuiMediaCave

This guide shows how to use MediaCave on the TVs and in the settings page.
To install MediaCave, see [INSTALL.md](INSTALL.md).

## Browse and play movies

- **Home** shows **Continue Watching**, **Recently Added** and genre rows.
  **Continue Watching** has movies and episodes with saved progress.
- Select a poster to open the **Details** page. Then select **Play** or **Resume**.
- **Mark watched** and **Mark unwatched** set the household status and clear the saved position.
- **Media info** shows the file, container, size, resolution, codecs, audio tracks and subtitle tracks.
- The Details page shows small badges for the video, audio and subtitle formats, such as `4K`, `HDR`, `Atmos` or `DA`.
- The Details page shows the cast as a row of small portraits with names.
  Select a portrait to see all movies with that actor.

To find movies with an actor, type the name in the **Movies** search field, for example `Tom Hanks`.
The search ignores case and accents, so `penelope cruz` finds Penélope Cruz.

To sort movies, select **Sort movies**. You can sort by title, release year or date added.
In Media Station X, press the menu button on a poster page to find **Sort movies**.
Movies with no release year come last.

To set how many items show on a page, open `/settings` and find **Display & Scaling (per device)**.
For each device, choose 8, 10, 12, 15, 20, 24, 30, 36 or 48 items per page.
Select **Save device display**, then open the section again.

## Watch TV shows

1. Open **TV Shows**.
2. Select a show. The page shows its overview.
3. Select a season, then an episode.

When an episode ends, MediaCave plays the next episode of the same show.
Autoplay continues across seasons and stops after the last episode.
Specials play in their own order.
Press **Back** to save the position and go back to the list.

**Mark watched** on a show or season changes all its episodes.

## Choose subtitles and audio

In the MediaCave player, select **Subtitles** or **Audio**.
The menu shows the available tracks and marks the active one.
To turn subtitles off, select **Off**.

When you select **Play**, MediaCave prepares one subtitle in this order: Danish, English, Vietnamese.

- First it uses a text subtitle that is in the video file.
- If there is none, it uses a saved subtitle or searches a subtitle provider.
- On the Shield, MediaCave opens VLC for image subtitles. It also opens VLC if the built-in player fails.
- On the Shield, MediaCave also opens VLC for Dolby Digital Plus (E-AC3), Dolby TrueHD and DTS audio.
  The built-in player plays these formats without sound. MediaCave checks the default audio track.
  To send the audio unchanged to your receiver, turn on **Audio → Digital audio output (passthrough)** in VLC.

If a movie has no subtitles, open its Details page and select **Fetch subtitles**.
MediaCave searches OpenSubtitles first and then Subdl, for Danish, Vietnamese and English.

On iPhone and iPad, select **Play in nPlayer** to open a video in nPlayer.

## Use the Shield with VLC

1. Install VLC on the Shield.
2. On a title, select **Play in VLC**, or open **Movies in VLC**.
3. Use the VLC audio and subtitle menus during playback.
4. Press **Back** to save the position and go back to Media Station X.

For subtitle files next to TV episodes, mount the NAS share in the Shield storage settings.
Then set `MEDIACAVE_SHIELD_SERIES_DIR`, for example to `/storage/MyNAS/serie`.
Give VLC permission to read that folder.

## Correct the movie information

If a movie or show has wrong information or a wrong poster:

1. Open its Details page or show page.
2. Select **Fetch TMDB info** or **Change TMDB info**.
3. Search by title, year or TMDB ID.
4. Select the correct match.

MediaCave saves the match. The TMDB poster then replaces a local poster file.
Later library scans keep this match.

To fetch TMDB information for the whole library now, open `/settings` and select **Fetch info & posters now**.

## Ask MediaCave

1. On the TV, select **Ask MediaCave**, then **Speak or type**.
2. Speak or type a title or a question, for example "Find an unwatched thriller under two hours."
3. Select **Search**.

To ask from your phone, scan the QR code on the TV and open the link.
Type or speak the question on the phone and select **Search**. The answer shows on the TV.
Select **Ask again** on a result page to continue the conversation.

Without an AI provider, MediaCave searches the catalog on your NAS.
This local search understands titles, actors, genres, "unwatched" and lengths such as "under 1h30min" or "under two hours".
For example: "Movies with Tom Hanks under two hours."
If the AI provider fails, MediaCave uses local search and shows the error from the provider.
For open questions, set up a provider:

1. Open **Library settings → Ask MediaCave**.
2. Select OpenAI, Claude, Gemini or DeepSeek.
3. Enter an API key. Leave **Model ID** empty to use the default model.
4. Select **Save AI settings**.

The provider receives your questions and facts about matching movies.
To remove the API key, select **Local search** and save.

## Browse photos and home videos

- Open **Photos → Photo folders** to browse albums.
  Photos can be JPEG, PNG, HEIC, HEIF, TIFF, MOV or MP4.
- Select a clip to play it, or select **Play slideshow** for photos.
- Open **Home videos** for the HomeVideos and Misc folders.
  Each clip has its own resume position.

## Choose the folders to import

1. Open `/settings`.
2. Choose a media source.
3. Select **Select all** to include all folders, now and in the future.
   Or select **Clear selection** and then open folders to include or exclude them.
4. Optional: enter a regular expression to limit the folders.
   For example, `^(Trip|Family)(/|$)` includes only Trip and Family.
   Use `^\.$` to match only the source root.
5. Select **Save selection**.

The importer applies the change. To add a new NAS share, mount it in Container Manager first.

You can also ask an AI client to change the folder rules.
For example: "Include Trip and its subfolders, keep my other rules, and save."
See [INSTALL.md](INSTALL.md#library-settings) to connect the client.

## Change the display size

Open `/settings` and find **Display & Scaling (per device)**.
Set the UI scale for LG TV, NVIDIA Shield, web browser, and phone or tablet.
Each device has its own value, from 25% to 150%. Select **Save device display**.

Original titles show in their own language.
Chinese titles also show the Hán-Việt reading, Japanese titles show Romaji, and Korean titles show Revised Romanization.
