"""Compare independent Rust imports and upgrades against the released 0.3.2 importer."""

import base64
import fcntl
import hashlib
import json
import os
import re
import runpy
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import types
from contextlib import contextmanager
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.parse import urljoin
from urllib.request import Request, urlopen

baseline = "77a8cbc7ee9c084314302a555852b208f409d2d1"
reference = os.environ.get("MEDIACAVE_TEST_REFERENCE")
old_source = (
    Path(reference).read_bytes()
    if reference
    else subprocess.check_output(
        ["git", "show", baseline + ":src/import_films.py"],
        cwd=Path(__file__).resolve().parents[1],
    )
)
assert (
    hashlib.sha256(old_source).hexdigest()
    == "294f56d1887fe32cc1915d2eb2eb18fa292fd8bd0f75d54669615014689a0c6a"
)
with tempfile.TemporaryDirectory() as reference_dir:
    script = Path(reference_dir) / "import_films.py"
    script.write_bytes(old_source)
    legacy = types.SimpleNamespace(**runpy.run_path(str(script)))


binary, media, manifest = (Path(p).resolve() for p in sys.argv[1:])
tables = ("film_sources", "episode_sources")


def wait(check):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        try:
            if check():
                return
        except (sqlite3.OperationalError, URLError):
            pass
        time.sleep(0.1)
    raise AssertionError("Import did not reach expected state")


@contextmanager
def server(db, roots):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        addr = "127.0.0.1:" + str(sock.getsockname()[1])
    env = {k: v for k, v in os.environ.items() if not k.startswith("MEDIACAVE_")}
    env.update(roots)
    proc = subprocess.Popen(
        [
            binary,
            "serve",
            "--listen",
            addr,
            "--base-url",
            "http://" + addr,
            "--media-dir",
            media,
            "--catalog",
            manifest,
            "--db",
            db,
        ],
        env=env,
    )
    try:

        def ready():
            with urlopen("http://" + addr + "/msx/start.json", timeout=1) as response:
                return response.status == 200

        wait(ready)
        yield "http://" + addr
    finally:
        proc.terminate()
        proc.wait(timeout=5)


def complete(db, count):
    with sqlite3.connect(db) as con:
        return (
            sum(
                con.execute(
                    f"SELECT count(*) FROM {table} JOIN film_assets USING(id) WHERE tracks IS NOT NULL AND json_extract(assets,'$.subtitles')!='{{}}'"
                ).fetchone()[0]
                for table in tables
            )
            == count
        )


def snapshot(db):
    result = {}
    raw = {}
    cache = db.with_suffix(".subtitles")
    with sqlite3.connect(db) as con:
        for table in tables:
            for path, id_, stamp, data, assets in con.execute(
                f"SELECT path,id,stamp,metadata,assets FROM {table} JOIN movies USING(id) JOIN film_assets USING(id)"
            ):
                details = json.loads(data)
                del details["id"]
                assets = json.loads(assets)
                raw[path] = id_, {k: t["file"] for k, t in assets["subtitles"].items()}
                for track in assets["subtitles"].values():
                    filename = track.pop("file")
                    track["content"] = (cache / filename).read_bytes()
                    track["format"] = Path(filename).suffix
                result[path] = stamp, details, assets
        result["shows"] = [
            (id_, json.loads(meta), poster)
            for id_, meta, poster in con.execute(
                "SELECT id,metadata,poster FROM shows ORDER BY id"
            )
        ]
    return result, raw


with tempfile.TemporaryDirectory() as tmp:
    tmp = Path(tmp)
    films = tmp / "film"
    series = tmp / "series"
    movie = films / "Tå /Mặt trăng 🌕 (2020).mkv"
    movie.parent.mkdir(parents=True)
    source = media / "two-tracks.mkv"
    shutil.copyfile(source, movie)
    old_file_time = 1600000000
    os.utime(movie, (old_file_time, old_file_time))
    poster = next((media / "Album").glob("*.jpg"))
    shutil.copyfile(poster, movie.parent / "poster.jpg")
    (movie.parent / "movie.nfo").write_text(
        "<movie><title>Local &amp; Lunar</title><year>2012</year><plot><![CDATA[Moon & sun]]></plot><director>A</director><genre>Space</genre><genre>Drama</genre><actor><name>B</name></actor><runtime>88</runtime></movie>"
    )
    subs = movie.parent / "Subs"
    subs.mkdir()
    caption = "1\n00:00:01,000 --> 00:00:02,000\nMånen\n"
    (subs / "da.srt").write_bytes(caption.encode("utf-16"))
    movie.with_suffix(".en.sdh.srt").write_bytes(caption.encode("cp1252"))
    movie.with_suffix(".vi.forced.srt").write_text(caption)
    movie.with_suffix(".es.srt").write_text(caption)
    excluded = films / "Extras"
    excluded.mkdir()
    shutil.copyfile(source, excluded / "Bonus.mkv")
    (films / "alias.mkv").symlink_to(movie)
    (films / "Empty.mp4").touch()
    episodes = series / "Demo" / "Season 02"
    episodes.mkdir(parents=True)
    episode = episodes / "Demo.S02E09.mkv"
    shutil.copyfile(source, episode)
    episode.with_suffix(".nfo").write_text(
        "<episodedetails><title>Test</title><showtitle>Demo</showtitle><season>3</season><episode>10</episode></episodedetails>"
    )
    episode.with_suffix(".srt").write_text(
        caption + "Jeg ved ikke hvad jeg skal sige til dig og mig."
    )
    shutil.copyfile(source, episodes / "Demo 2of4.mkv")
    skipped = series / "unknown.mp4"
    shutil.copyfile(media / "baseline.mp4", skipped)
    db = tmp / "legacy.sqlite"
    with server(db, {}):

        def schema():
            with sqlite3.connect(db) as con:
                return con.execute("SELECT count(*) FROM profiles").fetchone()[0]

        wait(schema)
    with sqlite3.connect(db) as con:
        cache = db.with_suffix(".subtitles")
        legacy.select.select = lambda *_: ([], [], [])
        for table, root in zip(tables, (films, series), strict=True):
            con.execute(
                f"CREATE TABLE {table}(path TEXT PRIMARY KEY,id TEXT UNIQUE NOT NULL,stamp TEXT NOT NULL,tracks TEXT,retry REAL DEFAULT 0)"
            )
            legacy.cycle(root, con, cache, set(), 300, os.getppid(), root == series)
        assert complete(db, 3)
        expected, legacy_rows = snapshot(db)
        sidecar_only = {
            k: (
                (
                    v[0],
                    v[1],
                    {
                        **v[2],
                        "subtitles": {
                            sk: sv
                            for sk, sv in v[2]["subtitles"].items()
                            if sv["format"] != ".vtt"
                        },
                    },
                )
                if k != "shows"
                else v
            )
            for k, v in expected.items()
        }
        movie_id = legacy_rows[str(movie.relative_to(films))][0]
        con.execute(
            "INSERT INTO playback(profile,movie,position,duration,watched,session) VALUES ('household',?,1929,6000,0,'saved')",
            (movie_id,),
        )
    roots = {"MEDIACAVE_FILM_DIR": str(films), "MEDIACAVE_SERIES_DIR": str(series)}
    for path in (tmp / "fresh.sqlite", db):
        with server(path, roots):
            wait(lambda path=path: complete(path, 2 if path != db else 3))
            actual, rows = snapshot(path)
            target = sidecar_only if path != db else expected
            assert actual == target, {
                k: (v, actual.get(k)) for k, v in target.items() if v != actual.get(k)
            }
            imported_id = rows[str(movie.relative_to(films))][0]
            def added_date():
                with sqlite3.connect(path) as con:
                    row = con.execute("SELECT added_at FROM movie_added WHERE id=?", (imported_id,)).fetchone()
                    return row and row[0]
            wait(added_date)
            if path != db:
                assert added_date() > old_file_time
            if path == db:
                assert added_date() == old_file_time
                assert rows == legacy_rows
                with sqlite3.connect(db) as con:
                    assert con.execute(
                        "SELECT position FROM playback WHERE movie=?", (movie_id,)
                    ).fetchone() == (1929,)
    orphan = cache / (movie_id + "-" + "a" * 32)
    orphan.mkdir()
    (orphan / "en.vtt").touch()
    stale = [orphan]
    for ext, name in [
        ("previews", "personal-" + "a" * 32 + "-0-1-360.jpg"),
        ("artwork", "tmdb-poster-" + "a" * 24 + ".jpg"),
        ("thumbs", "unused/1.jpg"),
    ]:
        path = db.with_suffix("." + ext) / name
        path.parent.mkdir(exist_ok=True, parents=True)
        path.touch()
        stale.append(path)
    keep = db.with_suffix(".artwork") / "family.jpg"
    keep.touch()
    live = cache / next(iter(legacy_rows[str(movie.relative_to(films))][1].values()))
    for path in [*stale, keep, live.parent]:
        os.utime(path, (1, 1))
    with (
        open(str(db) + ".import.lock", "a") as film_lock,
        open(str(db) + ".series.lock", "a") as tv_lock,
    ):
        for lock in (film_lock, tv_lock):
            fcntl.flock(lock, fcntl.LOCK_EX)
        with server(db, roots) as base:

            def items(route):
                with urlopen(base + route, timeout=2) as response:
                    return json.load(response)["items"]

            assert any(
                i["title"] == "Local & Lunar" and i["titleFooter"] == "Resume at 32:09"
                for i in items("/msx/movies.json?all=true")
            )
            assert any(i["title"] == "Demo" for i in items("/msx/shows.json"))
            calls = [
                ("search_movies", {"query": "Lunar"}),
                ("recommend_movies", {"genre": "Space", "max_runtime_minutes": 90}),
                ("movie_details", {"id": movie_id}),
            ]
            requests = [
                json.dumps(
                    {
                        "jsonrpc": "2.0",
                        "id": n,
                        "method": "tools/call",
                        "params": {"name": name, "arguments": args},
                    }
                )
                for n, (name, args) in enumerate(calls)
            ]
            reply = subprocess.run(
                [binary, "mcp", "--db", db],
                check=True,
                capture_output=True,
                input="\n".join(requests) + "\n",
                text=True,
                timeout=5,
            )
            search, recommend, details = [
                json.loads(line)["result"]["structuredContent"]
                for line in reply.stdout.splitlines()
            ]
            assert [m["id"] for m in search["movies"]] == [movie_id]
            assert recommend["movies"][0]["id"] == movie_id
            assert details["movie"]["playback"]["position_seconds"] == 1929
            for headers, code in [
                ({"Host": "unknown.invalid"}, 421),
                ({"Origin": "null"}, 403),
            ]:
                try:
                    urlopen(
                        Request(base + "/msx/start.json", headers=headers), timeout=2
                    )
                except HTTPError as e:
                    assert e.code == code
                else:
                    raise AssertionError(f"Expected HTTP {code}")
            for page, count in [("html5x", 2), ("vlc", 1)]:
                url = base + "/msx/" + page + ".html"
                with urlopen(url, timeout=2) as response:
                    scripts = re.findall(
                        r'<script[^>]* src="([^"]+)" integrity="sha384-([^"]+)"',
                        response.read().decode(),
                    )
                assert len(scripts) == count
                for src, digest in scripts:
                    assert urljoin(url, src).startswith(base + "/msx/vendor/")
                    with urlopen(urljoin(url, src), timeout=2) as response:
                        assert (
                            base64.b64encode(
                                hashlib.sha384(response.read()).digest()
                            ).decode()
                            == digest
                        )
            wait(lambda: all(not p.exists() for p in stale))
            assert keep.is_file() and live.is_file()
    movie.with_suffix(".vi.forced.srt").write_text(caption + "Updated")
    episode.unlink()
    with server(db, roots):
        wait(
            lambda: (
                complete(db, 2)
                and b"Updated"
                in snapshot(db)[0][str(movie.relative_to(films))][2]["subtitles"]
                    .get("vi-x-forced", {}).get("content", b"")
            )
        )
        _, updated = snapshot(db)
        assert updated[str(movie.relative_to(films))][0] == movie_id
        assert str(episode.relative_to(series)) not in updated
    (episodes / "Demo 2of4.mkv").unlink()
    with server(db, roots):

        def no_shows():
            with sqlite3.connect(db) as con:
                return con.execute("SELECT count(*) FROM shows").fetchone() == (0,)

        wait(no_shows)
print(
    "Restart before reindex passed for TV, MCP and resume. Cache cleanup and local player integrity passed. Python/Rust parity passed for discovery, metadata, shows, stamps, sidecars and embedded captions. Upgrade retained IDs, cached files and resume. Rescan handled changed and removed files."
)
