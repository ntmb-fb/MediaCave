"""Exercise series navigation, direct play and completion with an isolated database."""

import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from urllib.error import URLError
from urllib.request import Request, urlopen

binary, media = map(Path, sys.argv[1:])
binary, media = binary.resolve(), media.resolve()
catalog = Path(__file__).resolve().parents[1] / "examples/pilot.json"


def request(url, data=None, headers=None):
    body = None if data is None else json.dumps(data).encode()
    with urlopen(Request(url, data=body, headers=headers or {}), timeout=5) as response:
        raw = response.read()
        if response.headers.get_content_type() == "application/json":
            return json.loads(raw)
        return raw


def action(item):
    return item["action"].split(":", 1)[1]


def play(url):
    return request(url, {})["response"]["data"]


def play_url(item):
    buttons = request(action(item))["pages"][0]["items"]
    assert buttons[1]["label"] == "Media info"
    return action(buttons[0])


def report(vlc, pos, duration, code=-1):
    return request(
        base + vlc["resultPath"],
        {
            "event": "app:result",
            "id": vlc["launch"]["id"],
            "code": code,
            "extra": {"extra_position": pos, "extra_duration": duration},
        },
        {"Content-Type": "application/json"},
    )


def season_pages(platform="webos", layout="0,0,3,6"):
    menu = request(base + "/msx/menu.json?platform=" + platform)["menu"]
    grid = request(next(m["data"] for m in menu if m["label"] == "TV Shows"))
    assert grid["template"]["layout"] == layout
    shows = grid["items"]
    assert [s["title"] for s in shows] == ["Music", "Pilot"]
    detail = request(action(shows[1]))["pages"][0]["items"]
    assert any("A show synopsis" in tile.get("text", "") for tile in detail)
    grid = request(action(next(tile for tile in detail if tile.get("label") == "Seasons")))
    assert grid["template"]["layout"] == layout
    seasons = grid["items"]
    assert [s["title"] for s in seasons] == ["Season 1", "Season 2"]
    episode_grids = [request(action(s)) for s in seasons]
    assert all(grid["template"]["layout"] == layout for grid in episode_grids)
    return [grid["items"] for grid in episode_grids]


def check():
    for _ in range(150):
        try:
            s1, s2 = season_pages(layout="0,0,3,3")
            first, second = map(play_url, s1[:2])
            last = play_url(s2[0])
            if "html5x:subtitle:da:Dansk" in play(first)["data"]["properties"]:
                break
        except (URLError, AssertionError, StopIteration):
            pass
        time.sleep(0.1)
    else:
        raise AssertionError("Series or subtitles did not appear")
    request(
        base + "/settings/api/save_grid_display",
        {"movies": 8, "shows": 4, "videos": 8, "photos": 8},
        {"Content-Type": "application/json"},
    )
    shield_first = season_pages("android")[0][0]
    buttons = request(action(shield_first))["pages"][0]["items"]
    assert action(buttons[0]).endswith("player=html5x&shield=true")
    assert buttons[3]["label"] == "Play in VLC" and action(buttons[3]).endswith(
        "player=vlc"
    )
    assert (
        play(action(buttons[0]))["data"]["properties"]["button:content:action"]
        == "panel:request:player:options"
    )
    assert [i["title"].split(" · ")[0] for i in s1[:2]] == ["E02", "E10"]
    assert all(
        "episode-" not in i["action"]
        for i in request(base + "/msx/movies.json")["items"]
    )
    if not request(action(s1[0]))["headline"]:
        raise AssertionError("Missing episode details")
    lg = play(first)["data"]["properties"]
    assert request(lg["html5x:subtitle:da:Dansk"]).startswith(b"WEBVTT")
    request(
        lg["trigger:back"].split("accurate:")[1],
        {"video": {"data": {"position": 11, "duration": 60}}},
    )
    vlc = play(first.replace("html5x", "vlc"))["data"]
    assert vlc["launch"]["extra"]["position"] == 11000
    assert request(vlc["launch"]["uri"], headers={"Range": "bytes=16-31"}) == original
    assert report(vlc, 15400, 60000) == b""
    assert play(second)["data"]["properties"]["resume:position"] == "none"
    lg = play(first)["data"]["properties"]
    assert lg["resume:position"] == "15"
    done = lg["trigger:complete"].split(":", 1)[1]
    progress = lg["trigger:back"].split("accurate:")[1]
    request(
        progress, {"video": {"data": {"position": 60, "duration": 60, "ended": True}}}
    )
    request(progress, {"video": {"data": {"position": 59, "duration": 60}}})
    assert season_pages()[0][0]["titleFooter"] == "Watched"
    assert action(play(done)) == second
    assert play(done)["action"] == "[]"
    assert season_pages()[0][0]["titleFooter"] == "Watched"
    assert report(vlc, 0, 0) == b""
    vlc = play(second.replace("html5x", "vlc"))["data"]
    assert report(vlc, 0, 0, 0) == b""
    assert action(report(vlc, 0, 0)) == last.replace("html5x", "vlc")
    assert report(vlc, 0, 0) == b""
    props = play(last)["data"]["properties"]
    assert play(props["trigger:complete"].split(":", 1)[1])["action"] == "player:stop"
    assert play(action(season_pages()[1][-1]))["action"] == "reload:content"
    assert season_pages()[1][0]["titleFooter"] == ""
    assert season_pages()[0][0]["titleFooter"] == "Watched"
    first_detail = request(action(s1[0]))["pages"][0]["items"]
    toggle = next(b for b in first_detail if b.get("label") == "Mark unwatched")
    assert play(action(toggle))["action"] == "reload:content"
    assert season_pages()[0][0]["titleFooter"] == ""
    show = request(base + "/msx/shows.json")["items"][1]
    group = next(
        b
        for b in request(action(show))["pages"][0]["items"]
        if b.get("label") == "Mark watched"
    )
    assert play(action(group))["action"] == "reload:content"
    assert all(
        e["titleFooter"] == "Watched" for season in season_pages() for e in season[:-1]
    )
    return first


with tempfile.TemporaryDirectory() as work:
    root = Path(work)
    shows = root / "series"
    for show, name in [
        ("Pilot", "Pilot.S01E10"),
        ("Pilot", "Pilot.S01E02"),
        ("Pilot", "Pilot.S02E01"),
        ("Music", "Music 1of6"),
    ]:
        folder = shows / show
        folder.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(media / "two-tracks.mkv", folder / (name + ".mkv"))
    (shows / "Pilot/tvshow.nfo").write_text(
        "<tvshow><title>Pilot</title><plot>A show synopsis</plot></tvshow>"
    )
    (shows / "Pilot/Pilot.S01E02.srt").write_bytes(
        "1\n00:00:01,000 --> 00:00:02,000\nJeg ved ikke hvad jeg skal sige til dig og mig. Måske.\n".encode(
            "cp1252"
        )
    )
    with (media / "two-tracks.mkv").open("rb") as source:
        source.seek(16)
        original = source.read(16)
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        address = f"127.0.0.1:{listener.getsockname()[1]}"
    base = "http://" + address
    args = [
        binary,
        "serve",
        "--listen",
        address,
        "--base-url",
        base,
        "--catalog",
        catalog,
        "--media-dir",
        media,
        "--db",
        root / "test.sqlite",
    ]
    for attempt in range(2):
        env = {**os.environ, "MEDIACAVE_SERIES_DIR": str(shows)}
        if attempt:
            env["MEDIACAVE_SHIELD_SERIES_DIR"] = "/storage/NAS/TV Series"
        server = subprocess.Popen(args, env=env)
        try:
            if not attempt:
                first = check()
            else:
                for _ in range(100):
                    try:
                        s1, _ = season_pages()
                        break
                    except (URLError, AssertionError, StopIteration):
                        time.sleep(0.1)
                assert play_url(s1[0]) == first and s1[0]["titleFooter"] == "Watched"
                vlc = play(first.replace("html5x", "vlc") + "&subtitle=da")["data"]
                assert vlc["launch"]["uri"].startswith(base + "/media/movie/")
                assert (
                    vlc["launch"]["extra"]["subtitles_location"]
                    == "/storage/NAS/TV Series/Pilot/Pilot.S01E02.srt"
                )
                assert action(report(vlc, 60000, 60000)).endswith(
                    "player=vlc&subtitle=da"
                )
        finally:
            server.terminate()
            server.wait(timeout=5)
print(
    "Series catalog, LG and VLC autoplay, direct bytes, subtitles and persistent episode progress passed."
)
