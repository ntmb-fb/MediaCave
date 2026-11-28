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
        dict(template, id=f"id-{i:04}", title=f"Movie {i:04}", runtime_minutes=150) for i in range(1726)
    ]
    for i, movie in enumerate(movies):
        if i % 7:
            movie["year"] = 1990 + i % 30
    movies[0]["genres"] = movies[1]["genres"] = ["Thriller"]
    movies[0]["runtime_minutes"] = 75
    movies[1]["runtime_minutes"] = 95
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
        assert menu[0]["label"] == "Home" and menu[0]["focus"] and menu[0]["execute"]
        assert menu[-1]["data"].startswith("request:interaction:shield@")
        home = get(menu[0]["data"])["pages"][0]["items"]
        assert {"Continue Watching", "Recently Added"} <= {item.get("headline") for item in home}
        recent = [item["imageLabel"] for item in home if item.get("imageLabel")]
        newest = sorted(movies, key=lambda m: -m["added_at"])[:8]
        assert recent == [movie["title"] for movie in newest]
        with sqlite3.connect(root / "db") as db:
            db.executemany(
                "INSERT INTO playback(profile,movie,position,duration,watched,session,last_played) VALUES ('household',?,60,120,?,'test',?)",
                [("id-0000", 1, 99), ("id-0002", 0, 21), ("id-0003", 0, 22)],
            )
        home = get(menu[0]["data"])["pages"][0]["items"]
        resumes = [item for item in home if item.get("type") == "default" and "execute:" in item.get("action", "")]
        assert [item["imageLabel"] for item in resumes] == ["Movie 0003", "Movie 0002"]
        assert all(item["progress"] == 0.5 for item in resumes)
        assert any(item.get("label") == "Resume" and "/id-0003?" in item["action"] for item in home)
        for shield in (True, False):
            path = base + "/msx/ask-session"
            with urlopen(Request(path, data=json.dumps({"shield": shield}).encode(),
                                 headers={"Content-Type": "application/json"}), timeout=5) as response:
                session = json.load(response)["id"]
            with urlopen(base + "/msx/ask-qr/" + session, timeout=5) as response:
                assert response.headers.get_content_type() == "image/png"
                assert response.read(8) == b"\x89PNG\r\n\x1a\n"
            url = path + "/" + session
            with urlopen(url, timeout=5) as response:
                assert response.status == 204
            query = "Please find an unwatched thriller under two hours" if shield else "Find Movie 0002"
            with urlopen(Request(url, data=json.dumps({"query": query}).encode(),
                                 headers={"Content-Type": "application/json"}), timeout=5) as response:
                assert response.status == 204
            for attempt in range(100):
                with urlopen(url, timeout=5) as response:
                    if response.status == 200:
                        results = json.load(response)
                        break
                time.sleep(.03)
            else:
                raise AssertionError("Speech search did not return")
            follow, *hits = results["items"]
            assert follow["title"] == "Ask again"
            assert f"follow-{'shield' if shield else 'tv'}-{session}@" in follow["action"]
            assert [item["title"] for item in hits] == ["Movie 0001" if shield else "Movie 0002"]
            assert hits[0]["action"].endswith("shield=true" if shield else "shield=false")
            try:
                urlopen(Request(url, data=json.dumps({"query": "Find Movie 0003"}).encode(),
                                headers={"Content-Type": "application/json"}), timeout=5)
            except HTTPError as error:
                assert error.code == 409
            else:
                raise AssertionError("Expected 409 before follow-up")
            with urlopen(Request(url + "/follow-up", data=b"{}",
                                 headers={"Content-Type": "application/json"}), timeout=5) as response:
                assert response.status == 204
            with urlopen(Request(url, data=json.dumps({"query": "Find Movie 0003"}).encode(),
                                 headers={"Content-Type": "application/json"}), timeout=5) as response:
                assert response.status == 204
            for attempt in range(100):
                with urlopen(url, timeout=5) as response:
                    if response.status == 200:
                        results2 = json.load(response)
                        break
                time.sleep(.03)
            else:
                raise AssertionError("Follow-up speech search did not return")
            follow2, *hits2 = results2["items"]
            assert f"follow-{'shield' if shield else 'tv'}-{session}@" in follow2["action"]
            assert [item["title"] for item in hits2] == ["Movie 0003"]
            assert hits2[0]["action"].endswith("shield=true" if shield else "shield=false")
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
