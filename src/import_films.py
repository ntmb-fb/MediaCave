"""Discover read-only movies and publish their playback assets to the NAS catalog."""

import contextlib
import fcntl
import hashlib
import json
import os
import re
import select
import sqlite3
import subprocess
import sys
import tempfile
import time
import uuid
import xml.etree.ElementTree as ET
from pathlib import Path

VIDEO = {".mkv", ".mp4", ".m4v", ".webm"}
TEXT = {"subrip", "webvtt", "ass", "ssa", "mov_text", "text"}
LANG = {
    "da": ("da", "Dansk"),
    "dan": ("da", "Dansk"),
    "danish": ("da", "Dansk"),
    "dansk": ("da", "Dansk"),
    "en": ("en", "English"),
    "eng": ("en", "English"),
    "english": ("en", "English"),
    "vi": ("vi", "Tiếng Việt"),
    "vie": ("vi", "Tiếng Việt"),
    "vietnamese": ("vi", "Tiếng Việt"),
}
SKIP = {
    "#recycle",
    "extras",
    "featurettes",
    "trailers",
    "samples",
    "subs",
    "subtitles",
    "bdmv",
}


def identity(st):
    return (st.st_dev, st.st_ino)


def metadata(video, nfo, movie_id):
    result = {"id": movie_id, "title": video.stem}
    match = re.fullmatch(r"(.+?)\s*\((\d{4})\)", video.stem)
    if match:
        result.update(title=match[1].strip(), year=int(match[2]))
    if not nfo or nfo.stat().st_size > 2_000_000:
        return result
    try:
        movie = ET.parse(nfo).getroot()
    except (ET.ParseError, ValueError, LookupError):
        return result
    for field, tag in (
        ("title", "title"),
        ("director", "director"),
        ("overview", "plot"),
    ):
        value = (movie.findtext(tag) or "").strip()
        if value:
            result[field] = value
    for field, tag in (("year", "year"), ("runtime_minutes", "runtime")):
        value = (movie.findtext(tag) or "").strip()
        if re.fullmatch(r"[0-9]{1,4}", value):
            result[field] = int(value)
    for field, tag in (("genres", "genre"), ("cast", "actor/name")):
        result[field] = [
            elem.text.strip()
            for elem in movie.findall(tag)
            if elem.text and elem.text.strip()
        ]
    return result


def language(value):
    return LANG.get(re.split("[-_]", value.casefold())[0])


def track_key(lang, description, forced=False, sdh=False):
    words = set(re.findall(r"\w+", description.casefold()))
    code, label = lang
    if forced or "forced" in words:
        return code + "-x-forced", label + " (forced)"
    if sdh or words & {"sdh", "hi", "cc"}:
        return code + "-x-sdh", label + " (SDH)"
    return code, label


def untagged_language(path):
    try:
        words = set(re.findall(r"[^\W\d_]+", read_sidecar(path).casefold()))
    except (OSError, ValueError):
        return None
    markers = {
        "da": "ikke jeg hvad hvorfor hvordan måske noget også eller skal hvor mig dig",
        "en": "the what why with you your should because this that would have",
        "vi": "không tôi người được những chưa chuyện phải chúng một anh của",
    }
    matches = [
        code
        for code, tokens in markers.items()
        if len(words.intersection(tokens.split())) >= 5
    ]
    return LANG[matches[0]] if len(matches) == 1 else None


def sidecars(video, files, single, series=False):
    found = {}
    stem = video.stem.casefold()
    for p in sorted(files):
        if p.suffix.lower() not in {".srt", ".vtt"}:
            continue
        name = p.stem.casefold()
        if name == stem and series:
            lang = untagged_language(p)
            if lang:
                found.setdefault(track_key(lang, ""), p)
            continue
        if name.startswith(stem + "."):
            name = name[len(stem) + 1 :]
        elif not single or name.split(".")[0] not in LANG:
            continue
        name = re.sub(r"^(en|da|vi)sdh\b", r"\1.sdh", name)
        lang = language(name.split(".")[0])
        if lang:
            found.setdefault(track_key(lang, name), p)
    return found


def scan(root, manual, series=False):
    discovered = {}
    complete = True

    def failed(error):
        nonlocal complete
        complete = False
        print("Film scan:", error, file=sys.stderr)

    for directory, dirs, names in os.walk(root, onerror=failed):
        parent = Path(directory)
        dirs[:] = sorted(
            d
            for d in dirs
            if not d.startswith((".", "@", "#")) and d.casefold() not in SKIP
        )
        try:
            files = {
                n.casefold(): parent / n
                for n in names
                if not n.startswith((".", "@"))
                and not (parent / n).is_symlink()
                and (parent / n).is_file()
            }
            videos = [
                p for p in files.values() if p.suffix.lower() in VIDEO and p.is_file()
            ]
            if not videos:
                continue
            subtitles = list(files.values())
            for subdir in ("Subs", "subs", "Subtitles", "subtitles"):
                folder = parent / subdir
                if not folder.is_symlink() and folder.is_dir():
                    subtitles.extend(
                        p
                        for p in folder.iterdir()
                        if not p.is_symlink() and p.is_file()
                    )
            for video in videos:
                st = video.stat()
                if not st.st_size or identity(st) in manual:
                    continue
                stem = video.stem.casefold()
                nfo = files.get(stem + ".nfo")
                poster = next(
                    (
                        files[k]
                        for k in (
                            stem + "-poster.jpg",
                            stem + "-thumb.jpg",
                            stem + ".jpg",
                            stem + "-poster.png",
                        )
                        if k in files
                    ),
                    None,
                )
                if len(videos) == 1:
                    nfo = nfo or files.get("movie.nfo")
                    poster = poster or next(
                        (
                            files[k]
                            for k in ("poster.jpg", "poster.png", "folder.jpg")
                            if k in files
                        ),
                        None,
                    )
                subs = sidecars(video, subtitles, len(videos) == 1, series)

                def stamp(path):
                    info = path.stat()
                    return (
                        str(path.relative_to(root)),
                        info.st_size,
                        info.st_mtime_ns,
                        info.st_ino,
                    )

                signature = hashlib.sha256(
                    json.dumps(
                        [stamp(video), *[stamp(p) for p in subs.values()]]
                    ).encode()
                ).hexdigest()
                rel = str(video.relative_to(root))
                discovered[rel] = (
                    video,
                    signature,
                    subs,
                    nfo,
                    str(poster.relative_to(root)) if poster else None,
                )
        except OSError as error:
            failed(error)
    return discovered, complete


def read_sidecar(path):
    if path.stat().st_size > 2 * 1024 * 1024:
        raise ValueError("subtitle exceeds 2 MiB")
    raw = path.read_bytes()
    if raw.startswith((b"\xff\xfe", b"\xfe\xff")):
        return raw.decode("utf-16")
    try:
        return raw.decode("utf-8-sig")
    except UnicodeDecodeError:
        return raw.decode("cp1252")


def prepare(video, external, cache, movie_id):
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=cache) as stage:
        temp = Path(stage)
        selected = {}
        for (key, label), path in external.items():
            try:
                text = read_sidecar(path)
                if " --> " not in text:
                    raise ValueError("no timed cues")
                output = temp / (key + path.suffix.lower())
                output.write_text(text, encoding="utf-8")
                selected[key] = (label, output)
            except (OSError, ValueError) as err:
                print("Skipping subtitle", path, err, file=sys.stderr)
        info = subprocess.check_output(
            [
                "ffprobe",
                "-v",
                "error",
                "-select_streams",
                "s",
                "-show_entries",
                "stream=index,codec_name:stream_tags=language,title:stream_disposition=forced,hearing_impaired",
                "-of",
                "json",
                str(video),
            ],
            timeout=120,
        )
        outputs = []
        for s in json.loads(info).get("streams", []):
            tags = s.get("tags", {})
            lang = language(tags.get("language", ""))
            if s["codec_name"] not in TEXT or not lang:
                continue
            flags = s.get("disposition", {})
            key, label = track_key(
                lang,
                tags.get("title", ""),
                flags.get("forced"),
                flags.get("hearing_impaired"),
            )
            if key not in selected:
                output = temp / (key + ".vtt")
                outputs.extend(
                    [
                        "-map",
                        "0:" + str(s["index"]),
                        "-c:s",
                        "webvtt",
                        "-f",
                        "webvtt",
                        str(output),
                    ]
                )
                selected[key] = (label, output)
        if outputs:
            subprocess.run(
                [
                    "ffmpeg",
                    "-nostdin",
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-i",
                    str(video),
                    *outputs,
                ],
                check=True,
            )
        result = {}
        folder = cache / (movie_id + "-" + uuid.uuid4().hex)
        for key, (label, output) in selected.items():
            if (
                output.is_file()
                and 0 < output.stat().st_size <= 2 * 1024 * 1024
                and " --> " in output.read_text(encoding="utf-8")
            ):
                folder.mkdir(exist_ok=True)
                output.rename(folder / output.name)
                result[key] = {
                    "label": label,
                    "file": str(Path(folder.name) / output.name),
                }
        return result


def publish(db, movie_id, details, assets):
    db.execute(
        """INSERT INTO film_assets(id,assets) VALUES(?,?)
        ON CONFLICT(id) DO UPDATE SET assets=excluded.assets WHERE assets!=excluded.assets""",
        (movie_id, json.dumps(assets)),
    )
    db.execute(
        """INSERT INTO movies(id,metadata) VALUES(?,?)
        ON CONFLICT(id) DO UPDATE SET metadata=excluded.metadata WHERE metadata!=excluded.metadata""",
        (movie_id, json.dumps(details)),
    )


def episode_info(video, root, nfo):
    relative = video.relative_to(root)
    if len(relative.parts) < 2:
        return None
    show = relative.parts[0]
    stem = video.stem
    match = re.search(r"(?i)(?:^|[^a-z0-9])s(\d{1,3})e(\d{1,4})(?!\d)", stem)
    part = re.search(r"(?i)\b(\d+)of\d+\b", stem)
    season_folder = re.fullmatch(r"(?i)season[ ._-]*(\d+)", video.parent.name)
    season = int(match[1]) if match else int(season_folder[1]) if season_folder else 1
    number = int(match[2]) if match else int(part[1]) if part else None
    title = show
    if nfo and nfo.stat().st_size <= 2_000_000:
        try:
            node = ET.parse(nfo).getroot()
        except (ET.ParseError, ValueError, LookupError):
            node = None
        if node is not None and node.tag == "episodedetails":
            title = node.findtext("showtitle") or show
            for key in ("season", "episode"):
                val = (node.findtext(key) or "").strip()
                if re.fullmatch(r"[0-9]{1,4}", val):
                    if key == "season":
                        season = int(val)
                    else:
                        number = int(val)
    if number is None:
        return None
    return {
        "show_id": hashlib.sha256(show.encode()).hexdigest()[:24],
        "show": title.strip() or show,
        "season": season,
        "episode": number,
    }


def cycle(root, db, cache, manual, interval, parent_pid, series=False):
    films, complete = scan(root, manual, series)
    sources = "episode_sources" if series else "film_sources"
    known = dict(db.execute(f"SELECT path,id FROM {sources}"))
    visible = set()
    shows = {}
    pending = []
    for rel, (video, signature, external, nfo, poster) in films.items():
        episode = episode_info(video, root, nfo) if series else None
        if series and episode is None:
            continue
        if episode:
            folder = root / video.relative_to(root).parts[0]
            show_id = episode["show_id"]
            if show_id not in shows:
                nfo_file = folder / "tvshow.nfo"
                info = metadata(
                    folder,
                    nfo_file
                    if nfo_file.is_file() and not nfo_file.is_symlink()
                    else None,
                    show_id,
                )
                if not nfo_file.is_file():
                    info["title"] = episode["show"]
                art = next(
                    (
                        p
                        for p in (folder / "poster.jpg", folder / "poster.png")
                        if p.is_file() and not p.is_symlink()
                    ),
                    None,
                )
                shows[show_id] = info["title"]
                with db:
                    db.execute(
                        """INSERT INTO shows(id,metadata,poster) VALUES(?,?,?)
                        ON CONFLICT(id) DO UPDATE SET metadata=excluded.metadata,poster=excluded.poster
                        WHERE metadata!=excluded.metadata OR poster IS NOT excluded.poster""",
                        (
                            show_id,
                            json.dumps(info),
                            str(art.relative_to(root)) if art else None,
                        ),
                    )
            episode["show"] = shows[show_id]
        movie_id = known.get(rel) or (
            ("episode-" if series else "film-") + uuid.uuid4().hex
        )
        visible.add(movie_id)
        row = db.execute(
            f"SELECT stamp,tracks,retry FROM {sources} WHERE id=?", (movie_id,)
        ).fetchone()
        valid = row and row[0] == signature and row[1] is not None
        tracks = json.loads(row[1]) if valid else {}
        valid = valid and all((cache / t["file"]).is_file() for t in tracks.values())
        if not valid:
            tracks = {}
            if not row or row[0] != signature or row[2] <= time.time():
                pending.append((rel, movie_id, signature, external))
        try:
            details = metadata(video, nfo, movie_id)
        except OSError as error:
            print("Movie metadata:", rel, error, file=sys.stderr)
            details = metadata(video, None, movie_id)
        with db:
            db.execute(
                f"""INSERT INTO {sources}(path,id,stamp) VALUES(?,?,?)
            ON CONFLICT(path) DO UPDATE SET stamp=excluded.stamp,tracks=NULL,retry=0
            WHERE {sources}.stamp!=excluded.stamp""",
                (rel, movie_id, signature),
            )
            assets = {"video": rel, "poster": poster, "subtitles": tracks}
            if series:
                details["series"] = episode
                assets["series"] = True
                assets["sidecars"] = {
                    key: {"label": label, "file": str(path.relative_to(root))}
                    for (key, label), path in external.items()
                }
            publish(db, movie_id, details, assets)
    if complete:
        for (mid,) in db.execute(
            f"SELECT id FROM film_assets JOIN {sources} USING(id)"
        ).fetchall():
            if mid not in visible:
                with db:
                    db.execute("DELETE FROM movies WHERE id=?", (mid,))
                    db.execute("DELETE FROM film_assets WHERE id=?", (mid,))
    print(
        f"{sources} scan: {len(visible)} imported, {len(pending)} pending subtitle checks.",
        flush=True,
    )
    deadline = time.monotonic() + interval
    for rel, mid, sig, external in pending:
        if os.getppid() != parent_pid:
            return
        try:
            video = root / rel
            before = video.stat()
            tracks = prepare(video, external, cache, mid)
            after = video.stat()
            if (before.st_ino, before.st_size, before.st_mtime_ns) != (
                after.st_ino,
                after.st_size,
                after.st_mtime_ns,
            ):
                raise ValueError("movie changed during extraction")
            with db:
                db.execute(
                    f"UPDATE {sources} SET tracks=?,retry=0 WHERE id=? AND stamp=?",
                    (json.dumps(tracks), mid, sig),
                )
                db.execute(
                    "UPDATE film_assets SET assets=json_set(assets,'$.subtitles',json(?)) WHERE id=?",
                    (json.dumps(tracks), mid),
                )
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            with db:
                db.execute(
                    f"UPDATE {sources} SET retry=? WHERE id=?",
                    (time.time() + 3600, mid),
                )
            print("Subtitle import:", rel, str(error), file=sys.stderr)
        if time.monotonic() >= deadline:
            return
    select.select([sys.stdin], [], [], max(0, deadline - time.monotonic()))


def main():
    root, database, cache = map(Path, sys.argv[1:4])
    series = sys.argv[4] == "series"
    sources = "episode_sources" if series else "film_sources"
    parent_pid = os.getppid()
    paths = json.loads(sys.stdin.readline())
    with (
        open(
            str(database) + (".series.lock" if series else ".import.lock"), "a"
        ) as lock,
        contextlib.closing(sqlite3.connect(database, timeout=10)) as db,
    ):
        fcntl.flock(lock, fcntl.LOCK_EX)
        manual = {identity(Path(path).stat()) for path in paths}
        db.execute(f"""CREATE TABLE IF NOT EXISTS {sources} (
            path TEXT PRIMARY KEY,id TEXT UNIQUE NOT NULL,stamp TEXT NOT NULL,tracks TEXT,retry REAL DEFAULT 0)""")
        while os.getppid() == parent_pid:
            cycle(root, db, cache, manual, 300, parent_pid, series)


if __name__ == "__main__":
    main()
