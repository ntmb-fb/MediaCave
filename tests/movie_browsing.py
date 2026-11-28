"""Browse a catalog larger than the MSX page limit through the playback menus."""

import json
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen

binary, media, fixture = map(Path, sys.argv[1:])


def get(url):
    with urlopen(url, timeout=5) as response:
        return json.load(response)


def display_setting(method, data=None):
    request = Request(
        base + "/settings/api/" + method,
        data=json.dumps(data or {}).encode(),
        headers={"Content-Type": "application/json"},
    )
    with urlopen(request, timeout=5) as response:
        return json.load(response)


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    template = json.loads(fixture.read_text())["movies"][0]
    manifest = root / "catalog.json"
    movies = [
        dict(template, id=f"id-{i:04}", title=f"Movie {i:04}") for i in range(1726)
    ]
    for i, movie in enumerate(movies):
        if i % 7:
            movie["year"] = 1990 + i % 30
    manifest.write_text(json.dumps({"movies": movies, "albums": []}))
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        address = f"127.0.0.1:{sock.getsockname()[1]}"
    base = "http://" + address
    server = subprocess.Popen([
        binary.resolve(), "serve", "--base-url", base, "--listen", address,
        "--media-dir", media.resolve(), "--catalog", manifest, "--db", root / "db",
    ])
    try:
        for attempt in range(100):
            try:
                menu = get(base + "/msx/menu.json?platform=android")["menu"]
                break
            except URLError:
                if server.poll() is not None or attempt == 99:
                    raise
                time.sleep(0.1)
        defaults = dict.fromkeys(("movies", "shows", "videos", "photos"), 8)
        assert display_setting("get_grid_display") == defaults
        with sqlite3.connect(root / "db") as db:
            recorded = dict(db.execute("SELECT id, added_at FROM movie_added"))
            assert set(recorded) == {movie["id"] for movie in movies}
            for i, movie in enumerate(movies):
                movie["added_at"] = 1700000000 + i % 9
            db.executemany("UPDATE movie_added SET added_at=? WHERE id=?", [
                (m["added_at"], m["id"]) for m in movies
            ])
        for label in ("Movies", "Movies in VLC"):
            listing = get(next(item["data"] for item in menu if item["label"] == label))
            assert "1726" in listing["headline"] and len(listing["items"]) < 672
            sort_tile, *groups = listing["items"]
            assert sort_tile["title"] == "Sort movies"
            choices = get(sort_tile["action"].removeprefix("content:"))["items"]
            titles = []
            for group in groups:
                url = group["action"].removeprefix("content:")
                group_page = get(url)
                _, _, tile_width, tile_height = map(int, group_page["template"]["layout"].split(","))
                assert (12 // tile_width, 6 // tile_height) == (4, 2)
                assert group_page["template"]["imageFiller"] == "fit"
                items = group_page["items"]
                assert 0 < len(items) < 672
                titles.extend(item["title"] for item in items)
                assert all("image" in item for item in items)
                detail = items[-1]["action"].removeprefix("content:")
                assert ("player=html5x&shield=true" if label == "Movies" else "player=vlc") in detail
                assert get(detail)["pages"]
                assert get(url)["items"] == items
            assert titles == [movie["title"] for movie in movies]
            for choice in choices:
                order = choice["title"]
                ordered = get(choice["action"].removeprefix("content:"))
                sorted_titles = []
                for group in ordered["items"][1:]:
                    items = get(group["action"].removeprefix("content:"))["items"]
                    sorted_titles.extend(item["title"] for item in items)
                expected = movies
                if order == "Title Z–A":
                    expected = list(reversed(movies))
                elif order in ("Recently added", "First added"):
                    sign = -1 if order == "Recently added" else 1
                    expected = sorted(movies, key=lambda m: sign * m["added_at"])
                elif order in ("Newest first", "Oldest first"):
                    sign = -1 if order == "Newest first" else 1
                    expected = sorted(movies, key=lambda m: ("year" not in m, sign * m.get("year", 0)))
                assert sorted_titles == [m["title"] for m in expected], order
            assert {item["title"] for item in choices} == {
                "Title A–Z", "Title Z–A", "Newest first", "Oldest first", "Recently added", "First added",
            }
        small_list = base + "/msx/movies.json?player=html5x"
        assert get(small_list)["items"] == []
        for count, rows in [(4, 1), (12, 3), (8, 2)]:
            preferences = dict(defaults, movies=count)
            assert display_setting("save_grid_display", preferences) == preferences
            page = get(url)
            assert page["template"]["layout"] == f"0,0,3,{6 // rows}"
            assert page["options"]["items"][0]["title"] == "Sort movies"
        try:
            display_setting("save_grid_display", dict(defaults, movies=4, photos=7))
        except HTTPError as error:
            assert error.code == 400
        else:
            raise AssertionError("Invalid grid size accepted")
        assert display_setting("get_grid_display") == defaults
    finally:
        server.terminate()
        server.wait(timeout=5)
