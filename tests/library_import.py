"""Check whole-library enrichment and personal media through the TV routes."""

import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qs, urlsplit
from urllib.request import Request, urlopen

binary, media, catalog = [Path(p).resolve() for p in sys.argv[1:]]
jpeg = next((media / "Album").glob("*.jpg")).read_bytes()
remote_id = "a" * 32


class Jellyfin(BaseHTTPRequestHandler):
    offline = False
    poster_reads = 0
    backdrop_reads = 0

    def do_GET(self):
        if self.headers.get("Authorization") != 'MediaBrowser Token="fixture%2Dkey"':
            return self.send_error(401)
        url = urlsplit(self.path)
        if self.offline:
            return self.send_error(503)
        if url.path == "/jellyfin/Items":
            offset = int(parse_qs(url.query)["StartIndex"][0])
            folder = ["A", "T"][offset]
            item = {
                "Id": remote_id if offset else "b" * 32,
                "Name": "Jellyfin title " + folder,
                "Overview": "Jellyfin plot " + folder,
                "Path": f"/other/container/movies/{folder}/Example (2020).mp4",
                "Genres": ["Drama"],
                "ProductionYear": 2020,
                "RunTimeTicks": 600_000_000,
                "People": [{"Type": "Director", "Name": "Example Director"}],
                "ImageTags": {"Primary": "v1"},
                "BackdropImageTags": ["wide"] if offset else [],
            }
            data = json.dumps({"Items": [item], "TotalRecordCount": 2}).encode()
        elif url.path == "/jellyfin/Items/" + remote_id + "/Images/Primary":
            Jellyfin.poster_reads += 1
            data = jpeg
        elif url.path == "/jellyfin/Items/" + remote_id + "/Images/Backdrop/0":
            Jellyfin.backdrop_reads += 1
            data = jpeg
        else:
            return self.send_error(404)
        self.send_response(200)
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *_args):
        pass


def fetch(url, data=None, headers=None):
    with urlopen(Request(url, data=data, headers=headers or {}), timeout=15) as res:
        return res.status, res.read()


def get(url):
    return json.loads(fetch(url)[1])


def link(tile):
    return tile["action"].split(":", 1)[1]


def tile(page, title):
    return next(i for i in page["items"] if i.get("title") == title)


def wait_for(fn):
    for _ in range(120):
        try:
            return fn()
        except (StopIteration, URLError, AssertionError):
            time.sleep(0.15)
    raise RuntimeError("Catalog did not become ready")


def check():
    menu = get(base + "/msx/menu.json?platform=android")["menu"]

    def menu_url(label):
        return next(m["data"] for m in menu if m["label"] == label)

    movies = get(menu_url("Movies"))
    movie = tile(movies, "Local title")
    remote = tile(movies, "Jellyfin title A")
    assert fetch(movie["image"])[1] == jpeg
    assert fetch(remote["image"])[1] == jpeg
    assert Jellyfin.poster_reads == 1
    image = link(movie).split("?")[0].replace("/msx/details/", "/media/backdrop/") + ".jpg"
    assert fetch(image)[1] == jpeg == fetch(image)[1]
    assert Jellyfin.backdrop_reads == 1
    details = json.dumps(get(link(movie)))
    assert "Jellyfin plot T" in details and "Example Director" in details
    assert "fixture-key" not in details
    photos = get(link(tile(get(menu_url("Photos")), "Photo folders")))
    assert {i["title"] for i in photos["items"]} == {"Astro", "Trip"}
    astro = get(link(tile(photos, "Astro")))
    assert {i["title"] for i in astro["items"]} == {
        "Play slideshow",
        "Stacked",
        "Moon.jpg",
    }
    stacks = get(link(tile(astro, "Stacked")))
    assert tile(stacks, "Nebula")
    trip = get(link(tile(photos, "Trip")))
    img = tile(trip, "Blue [final].heic")
    assert fetch(link(img))[1].startswith(b"\xff\xd8\xff") and fetch(img["image"])[
        1
    ].startswith(b"\xff\xd8")
    assert len(get(link(tile(trip, "Play slideshow")))["items"]) == 1
    for filename in ("Phone.mov", "Phone.mp4"):
        clip = tile(trip, filename)
        play = json.loads(fetch(link(clip), b"{}")[1])["response"]["data"]
        url = parse_qs(urlsplit(play["action"].split("video:plugin:", 1)[1]).query)[
            "url"
        ][0]
        code, chunk = fetch(url, headers={"Range": "bytes=8-23"})
        assert code == 206 and chunk == original[8:24]
    sources = get(menu_url("Home videos"))
    assert {i["title"] for i in sources["items"]} == {"HomeVideos", "Misc"}
    for name in ("HomeVideos", "Misc"):
        folder = get(link(tile(sources, name)))
        clip = tile(folder, "Clip.mkv")
        launch = json.loads(fetch(link(clip["options"]["items"][0]), b"{}")[1])[
            "response"
        ]["data"]["data"]
        assert launch["launch"]["uri"].endswith(".mkv")
        result = {
            "event": "app:result",
            "id": launch["launch"]["id"],
            "code": -1,
            "extra": {"extra_position": 12000, "extra_duration": 60000},
        }
        fetch(
            base + launch["resultPath"],
            json.dumps(result).encode(),
            {"Content-Type": "application/json"},
        )
        assert (
            tile(get(link(tile(sources, name))), "Clip.mkv")["titleFooter"]
            == "Resume at 0:12"
        )
    return link(movie)


def check_settings(first):
    def post(path, payload, token=None, origin=None):
        headers = {
            "Content-Type": "application/json",
        }
        if token:
            headers["Authorization"] = "Bearer " + token
        if origin:
            headers["Origin"] = origin
        try:
            status, data = fetch(base + path, json.dumps(payload).encode(), headers)
            return status, json.loads(data)
        except HTTPError as error:
            return error.code, error.read()

    def api(method, args):
        return post("/settings/api/" + method, args)

    def rpc(method, params):
        return post(
            "/mcp/settings",
            {"jsonrpc": "2.0", "id": 3, "method": method, "params": params},
            "fixture-admin" if first else "new-fixture-token-for-ai",
        )[1]["result"]

    settings = fetch(base + "/settings")[1]
    assert b"Select all" in settings and b"Items per page" in settings and b"Performance" in settings
    preferences = {"movies": 8, "shows": 8, "videos": 4, "photos": 12}
    if first:
        assert api("save_grid_display", preferences) == (200, preferences)
    assert api("get_grid_display", {}) == (200, preferences)
    perf = api("get_performance_settings", {})[1]
    if first:
        assert perf == {
            "scan_interval_minutes": 30,
            "extract_embedded_subtitles": True,
            "preview_workers": 1,
            "revision": 0,
        }
        assert (
            api(
                "save_performance_settings",
                {
                    "scan_interval_minutes": 7,
                    "extract_embedded_subtitles": True,
                    "preview_workers": 1,
                    "revision": 0,
                },
            )[0]
            == 400
        )
        assert (
            api(
                "save_performance_settings",
                {
                    "scan_interval_minutes": 30,
                    "extract_embedded_subtitles": True,
                    "preview_workers": 3,
                    "revision": 0,
                },
            )[0]
            == 400
        )
        code, saved_perf = api(
            "save_performance_settings",
            {
                "scan_interval_minutes": 60,
                "extract_embedded_subtitles": False,
                "preview_workers": 2,
                "revision": 0,
            },
        )
        assert code == 200 and saved_perf == {
            "scan_interval_minutes": 60,
            "extract_embedded_subtitles": False,
            "preview_workers": 2,
            "revision": 1,
        }
        assert (
            api(
                "save_performance_settings",
                {
                    "scan_interval_minutes": 15,
                    "extract_embedded_subtitles": True,
                    "preview_workers": 1,
                    "revision": 0,
                },
            )[0]
            == 409
        )
    else:
        assert perf == {
            "scan_interval_minutes": 60,
            "extract_embedded_subtitles": False,
            "preview_workers": 2,
            "revision": 1,
        }
    menu = get(base + "/msx/menu.json")["menu"]
    albums = get(next(item["data"] for item in menu if item["label"] == "Photos"))
    assert albums["template"]["layout"] == "0,0,3,2"
    folders = get(link(tile(albums, "Photo folders")))
    assert folders["template"]["layout"] == "0,0,3,2"
    trip = get(link(tile(folders, "Trip")))
    assert trip["template"]["layout"] == "0,0,3,2"
    videos = get(next(item["data"] for item in menu if item["label"] == "Home videos"))
    assert videos["template"]["layout"] == "0,0,3,6"
    assert get(link(tile(videos, "Misc")))["template"]["layout"] == "0,0,3,6"
    provider_status = api("get_ai_connection", {})[1]
    if first:
        assert provider_status == {"provider":"", "model":"", "has_key":False, "revision":0}
        edit = {"provider":"gemini", "model":"", "api_key":"fixture-ai-key", "revision":0}
        code, saved_ai = api("save_ai_connection", edit)
        assert code == 200 and saved_ai["has_key"] and saved_ai["provider"] == "gemini"
        assert "fixture-ai-key" not in json.dumps(saved_ai)
        assert api("save_ai_connection", edit)[0] == 409
        assert api("save_ai_connection", {"provider":"openai", "model":"", "api_key":None, "revision":1})[0] == 400
    else:
        assert provider_status["has_key"] and provider_status["provider"] == "gemini"
        disconnect = {"provider":None,"model":"","api_key":None,"revision":1}
        assert api("save_ai_connection", disconnect)[1]["has_key"] is False
    saved = api("get_connections", {})[1]
    jelly_url = saved["url"]
    assert jelly_url.endswith("/jellyfin") and saved["has_key"] and saved["mcp_enabled"]
    assert "fixture-key" not in json.dumps(saved)
    assert (
        post("/settings/api/get_connections", {}, origin="http://elsewhere.invalid")[0]
        == 403
    )
    assert post("/mcp/settings", {})[0] == 401
    assert post("/mcp/settings", {}, "wrong")[0] == 401
    tools = rpc("tools/list", {})["tools"]
    assert (
        len(tools) == 3
        and sum(not t["annotations"]["readOnlyHint"] for t in tools) == 1
    )
    key = "get_library_settings"
    config = rpc("tools/call", {"name": key})["structuredContent"]
    assert config == api(key, {})[1]
    photo = next(item for item in config["sources"] if item["source"] == "photo")
    rules = {"select_all": True, "rules": {}, "regex": "^Trip(/|$)"}
    if not first:
        assert photo["revision"] == 1 and photo["policy"] == rules
        return
    revision = photo["revision"]
    inputs = {"source": "photo", "revision": revision, "policy": rules}
    folders = api("browse_library_folders", inputs)[1]["folders"]
    assert [f["name"] for f in folders if f["matches"]] == ["Trip"]
    assert all(f["selected"] for f in folders)
    assert (
        api("browse_library_folders", {**inputs, "path": None})[1]["folders"] == folders
    )
    assert api("set_library_folders", {"source": "photo", "policy": rules})[0] == 400
    assert api("set_library_folders", {**inputs, "revision": "0"})[0] == 400
    assert api("browse_library_folders", {**inputs, "path": "../film"})[0] == 400
    assert api("browse_library_folders", {**inputs, "path": "Trip/Skip"})[0] == 400
    assert (
        api("set_library_folders", {**inputs, "policy": {**rules, "regex": "["}})[0]
        == 400
    )
    assert (
        rpc("tools/call", {"name": "set_library_folders", "arguments": inputs})[
            "structuredContent"
        ]["revision"]
        == 1
    )
    assert api("set_library_folders", inputs)[0] == 409

    def rescan():
        page = get(base + "/msx/albums.json")
        items = get(link(tile(page, "Photo folders")))["items"]
        assert [item["title"] for item in items] == ["Trip"]

    wait_for(rescan)
    bridge = root / "mcp-client.mjs"
    bridge.write_bytes(fetch(base + "/settings/mcp-client.mjs")[1])
    line = json.dumps({"jsonrpc": "2.0", "id": 4, "method": "tools/list"}) + "\n"
    reply = subprocess.check_output(
        ["node", bridge],
        text=True,
        input=line,
        env={**env, "MEDIACAVE_SETTINGS_URL": base + "/mcp/settings"},
    )
    assert json.loads(reply)["result"]["tools"] == tools

    assert (
        api("save_jellyfin", {"url": "http://elsewhere.invalid", "revision": 0})[0]
        == 400
    )
    assert api("save_jellyfin", {"url": jelly_url, "revision": 0})[1]["revision"] == 0
    assert api("save_jellyfin", {"url": "", "revision": 0})[1]["has_key"] is False

    def local_only():
        movies = get(base + "/msx/movies.json")["items"]
        assert "Jellyfin title A" not in {m.get("title") for m in movies}
        assert any(m.get("title") == "Example" for m in movies)

    wait_for(local_only)
    assert (
        api(
            "save_jellyfin", {"url": jelly_url, "revision": 0, "api_key": "fixture-key"}
        )[0]
        == 409
    )
    updated = api(
        "save_jellyfin", {"url": jelly_url, "revision": 1, "api_key": "fixture-key"}
    )[1]
    assert updated["has_key"] and updated["revision"] == 2
    wait_for(lambda: tile(get(base + "/msx/movies.json"), "Jellyfin title A"))
    assert (
        api("save_mcp_access", {"revision": 0, "token": "new-fixture-token-for-ai"})[0]
        == 200
    )
    assert post("/mcp/settings", {}, "fixture-admin")[0] == 401


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    poster = next((media / "Album").glob("*.jpg"))
    original = (media / "baseline.mp4").read_bytes()
    for dirname in (
        "film/T",
        "film/A",
        "photo/Astro/Stacked/Nebula",
        "photo/Astro/Sun",
        "photo/Trip",
        "photo/AstroInbox",
        "photo/PhotoInbox",
        "home",
        "misc",
    ):
        (root / dirname).mkdir(parents=True)
    for part in ("A", "T"):
        (root / "film" / part / "Example (2020).mp4").write_bytes(original)
    shutil.copy(poster, root / "film/A/poster.jpg")
    (root / "film/T/movie.nfo").write_text("<movie><title>Local title</title></movie>")
    for name in (
        "Astro/Moon.jpg",
        "Astro/Stacked/Nebula/Test.jpg",
        "Astro/Sun/Hidden.jpg",
        "AstroInbox/A.jpg",
        "PhotoInbox/B.jpg",
    ):
        shutil.copy(poster, root / "photo" / name)
    (root / "photo/Trip/Skip").symlink_to(
        root / "photo/PhotoInbox", target_is_directory=True
    )
    shutil.copy(
        Path(__file__).parent / "fixtures/blue.heic",
        root / "photo/Trip/Blue [final].heic",
    )
    for ext in ("mov", "mp4"):
        (root / "photo/Trip" / ("Phone." + ext)).write_bytes(original)
    for name in ("home", "misc"):
        shutil.copy(media / "two-tracks.mkv", root / name / "Clip.mkv")
    api = ThreadingHTTPServer(("127.0.0.1", 0), Jellyfin)
    threading.Thread(target=api.serve_forever, daemon=True).start()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        address = "127.0.0.1:" + str(sock.getsockname()[1])
    base = "http://" + address
    env = {
        **os.environ,
        "MEDIACAVE_FILM_DIR": str(root / "film"),
        "MEDIACAVE_PHOTO_DIR": str(root / "photo"),
        "MEDIACAVE_HOMEVIDEOS_DIR": str(root / "home"),
        "MEDIACAVE_MISC_VIDEO_DIR": str(root / "misc"),
        "MEDIACAVE_JELLYFIN_URL": f"http://127.0.0.1:{api.server_port}/jellyfin",
        "MEDIACAVE_JELLYFIN_API_KEY": "fixture-key",
        "MEDIACAVE_SETTINGS_TOKEN": "fixture-admin",
    }
    for first in (True, False):
        server = subprocess.Popen(
            [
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
                root / "state.sqlite",
            ],
            env=env
            if first
            else {
                k: v
                for k, v in env.items()
                if k
                not in {
                    "MEDIACAVE_SETTINGS_TOKEN",
                    "MEDIACAVE_JELLYFIN_URL",
                    "MEDIACAVE_JELLYFIN_API_KEY",
                }
            },
        )
        try:
            if first:
                stable = wait_for(check)
            else:
                current = wait_for(
                    lambda: tile(get(base + "/msx/movies.json"), "Local title")
                )
                assert link(current).split("?")[0] == stable.split("?")[0]
                assert fetch(current["image"])[1] == jpeg and Jellyfin.poster_reads == 1
                assert "Jellyfin plot T" in json.dumps(get(link(current)))
            check_settings(first)
        finally:
            server.terminate()
            server.wait(timeout=5)
        for f in (root / "state.artwork").glob("library-*.json"):
            os.utime(f, (1, 1))
        Jellyfin.offline = True
    api.shutdown()
print(
    "Verified local-first Jellyfin metadata, cached posters, private folder filters, HEIC previews and direct home video playback."
)
