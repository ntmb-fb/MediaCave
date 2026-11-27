"""Compare independent Rust imports and upgrades against the released 0.3.2 importer."""

import hashlib
import json
import os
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
from urllib.error import URLError
from urllib.request import urlopen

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
        yield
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
        movie_id = legacy_rows[str(movie.relative_to(films))][0]
        con.execute(
            "INSERT INTO playback VALUES ('household',?,1929,6000,0,'saved')",
            (movie_id,),
        )
    roots = {"MEDIACAVE_FILM_DIR": str(films), "MEDIACAVE_SERIES_DIR": str(series)}
    for path in (tmp / "fresh.sqlite", db):
        with server(path, roots):
            wait(lambda path=path: complete(path, 3))
            actual, rows = snapshot(path)
            assert actual == expected, {
                k: (v, actual.get(k)) for k, v in expected.items() if v != actual.get(k)
            }
            if path == db:
                assert rows == legacy_rows
                with sqlite3.connect(db) as con:
                    assert con.execute(
                        "SELECT position FROM playback WHERE movie=?", (movie_id,)
                    ).fetchone() == (1929,)
    movie.with_suffix(".vi.forced.srt").write_text(caption + "Updated")
    episode.unlink()
    with server(db, roots):
        wait(
            lambda: (
                complete(db, 2)
                and b"Updated"
                in snapshot(db)[0][str(movie.relative_to(films))][2]["subtitles"][
                    "vi-x-forced"
                ]["content"]
            )
        )
        _, updated = snapshot(db)
        assert updated[str(movie.relative_to(films))][0] == movie_id
        assert str(episode.relative_to(series)) not in updated
print(
    "Python/Rust parity passed for discovery, metadata, shows, stamps, sidecars and embedded captions. Upgrade retained IDs, cached files and resume. Rescan handled changed and removed files."
)
