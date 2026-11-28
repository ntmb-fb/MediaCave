"""Verify the /tv Cinema Web UI endpoints, playback sync, AI search, and manual subtitle fetch."""

import io
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.error import URLError
from urllib.parse import parse_qs, urlsplit
from urllib.request import Request, urlopen

binary, media, catalog = [Path(p).resolve() for p in sys.argv[1:]]
jpeg = next((media / "Album").glob("*.jpg")).read_bytes()


def make_zip(name, text):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        zf.writestr(name, text.encode("utf-8"))
    return buf.getvalue()


vi_zip = make_zip("movie.vi.srt", "1\n00:00:01,000 --> 00:00:02,000\nXin chao\n")


class MockProviders(BaseHTTPRequestHandler):
    sub_hits = 0
    lg_resets = 0

    def do_GET(self):
        if self.path.startswith("/lg/ResetDevModeSession.dev"):
            assert parse_qs(urlsplit(self.path).query).get("sessionToken") == ["fixture-lg-token"]
            MockProviders.lg_resets += 1
            data = json.dumps({"result": "success", "errorCode": "200"}).encode()
        elif self.path.startswith("/tmdb/search/movie"):
            data = json.dumps(
                {"results": [{"id": 603, "title": "Matrix", "release_date": "1999-03-31"}]}
            ).encode()
        elif self.path.startswith("/tmdb/movie/603"):
            data = json.dumps(
                {
                    "id": 603,
                    "imdb_id": "tt0133093",
                    "title": "The Matrix",
                    "overview": "A hacker discovers reality.",
                    "release_date": "1999-03-31",
                    "runtime": 136,
                    "genres": [{"name": "Science Fiction"}, {"name": "Action"}],
                    "poster_path": "/matrixPoster.jpg",
                    "backdrop_path": "/matrixBackdrop.jpg",
                    "credits": {
                        "crew": [{"job": "Director", "name": "Wachowski"}],
                        "cast": [{"name": "Keanu Reeves"}],
                    },
                }
            ).encode()
        elif self.path.startswith("/tmdbi/"):
            data = jpeg
        elif self.path.startswith("/os/subtitles"):
            MockProviders.sub_hits += 1
            data = json.dumps(
                {
                    "data": [
                        {
                            "attributes": {
                                "language": "en",
                                "moviehash_match": True,
                                "download_count": 500,
                                "files": [{"file_id": 77}],
                            }
                        }
                    ]
                }
            ).encode()
        elif self.path == "/osfile/77.srt":
            data = b"1\n00:00:01,000 --> 00:00:02,000\nFollow the white rabbit\n"
        elif self.path.startswith("/subdl/subtitles"):
            MockProviders.sub_hits += 1
            data = json.dumps(
                {"subtitles": [{"lang": "vietnamese", "url": "/dl/vi.zip"}]}
            ).encode()
        elif self.path == "/dl/vi.zip":
            data = vi_zip
        else:
            return self.send_error(404)
        self.send_response(200)
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        if self.path == "/os/download":
            link = f"http://127.0.0.1:{self.server.server_port}/osfile/77.srt"
            self.send_response(200)
            self.end_headers()
            self.wfile.write(json.dumps({"link": link}).encode())
            return
        self.send_error(404)

    def log_message(self, *_args):
        pass


def call(url, body=None):
    data = None if body is None else json.dumps(body).encode()
    headers = {"Content-Type": "application/json"} if body is not None else {}
    with urlopen(Request(url, data=data, headers=headers), timeout=10) as res:
        return res.status, dict(res.headers.items()), res.read()


def get_json(url):
    return json.loads(call(url)[2])


def post_json(url, body):
    return json.loads(call(url, body)[2])


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    (root / "film/Matrix").mkdir(parents=True)
    (root / "photo/Trip").mkdir(parents=True)
    (root / "home").mkdir(parents=True)
    shutil.copy(media / "baseline.mp4", root / "film/Matrix/Matrix (1999).mp4")
    shutil.copy(poster := next((media / "Album").glob("*.jpg")), root / "photo/Trip/View.jpg")
    shutil.copy(media / "baseline.mp4", root / "home/Clip.mp4")

    mock = ThreadingHTTPServer(("127.0.0.1", 0), MockProviders)
    threading.Thread(target=mock.serve_forever, daemon=True).start()
    pbase = f"http://127.0.0.1:{mock.server_port}"

    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        addr = f"127.0.0.1:{s.getsockname()[1]}"
    base = "http://" + addr
    env = {
        **os.environ,
        "MEDIACAVE_FILM_DIR": str(root / "film"),
        "MEDIACAVE_PHOTO_DIR": str(root / "photo"),
        "MEDIACAVE_HOMEVIDEOS_DIR": str(root / "home"),
        "MEDIACAVE_TMDB_BASE_URL": f"{pbase}/tmdb",
        "MEDIACAVE_TMDB_IMAGE_BASE_URL": f"{pbase}/tmdbi",
        "MEDIACAVE_TMDB_API_KEY": "test-tmdb",
        "MEDIACAVE_OPENSUBTITLES_BASE_URL": f"{pbase}/os",
        "MEDIACAVE_OPENSUBTITLES_API_KEY": "test-os",
        "MEDIACAVE_SUBDL_BASE_URL": f"{pbase}/subdl",
        "MEDIACAVE_SUBDL_DOWNLOAD_BASE_URL": pbase,
        "MEDIACAVE_SUBDL_API_KEY": "test-subdl",
        "MEDIACAVE_LG_DEVMODE_BASE_URL": f"{pbase}/lg",
    }
    proc = subprocess.Popen(
        [
            binary,
            "serve",
            "--listen",
            addr,
            "--base-url",
            base,
            "--catalog",
            catalog,
            "--media-dir",
            media,
            "--db",
            root / "state.sqlite",
        ],
        env=env,
    )
    try:
        for _ in range(120):
            try:
                boot = get_json(base + "/tv/api/bootstrap")
                if any(m["title"] == "The Matrix" for m in boot["recent"]):
                    break
            except (URLError, AssertionError):
                pass
            time.sleep(0.15)
        else:
            raise AssertionError("TMDB movie did not appear in /tv/api/bootstrap")

        status, headers, html = call(base + "/tv")
        assert status == 200 and headers.get("cache-control") == "no-store"
        assert "Bui’s Media Cave".encode() in html

        lg0 = post_json(base + "/settings/api/get_lg_devmode", {})
        assert lg0["enabled"] is False and lg0["has_token"] is False
        lg1 = post_json(
            base + "/settings/api/save_lg_devmode",
            {"enabled": True, "session_token": "fixture-lg-token", "revision": 0},
        )
        assert lg1["enabled"] is True and lg1["has_token"] is True
        assert "fixture-lg-token" not in json.dumps(lg1)
        for _ in range(50):
            if MockProviders.lg_resets >= 1:
                break
            time.sleep(0.1)
        assert MockProviders.lg_resets >= 1
        lg2 = post_json(base + "/settings/api/renew_lg_devmode_now", {})
        assert lg2["last_status"] == "Renewed" and lg2["last_renewed_at"] > 0 and MockProviders.lg_resets >= 2
        lg3 = post_json(
            base + "/settings/api/save_lg_devmode",
            {"enabled": False, "session_token": None, "revision": 1},
        )
        assert lg3["enabled"] is False and lg3["has_token"] is True

        movies = get_json(base + "/tv/api/movies?sort=title")["items"]
        matrix = next(m for m in movies if m["title"] == "The Matrix")
        assert matrix["poster"].startswith(base + "/media/poster/")

        # Details load must NOT hit subtitle providers
        detail = get_json(f"{base}/tv/api/details/{matrix['id']}")
        assert MockProviders.sub_hits == 0
        assert detail["subtitles"] == []
        assert detail["director"] == "Wachowski"

        # Save progress from Web UI and confirm both /tv and /msx see it
        post_json(
            f"{base}/tv/api/progress/{matrix['id']}",
            {"position": 45.0, "duration": 180.0, "ended": False},
        )
        boot2 = get_json(base + "/tv/api/bootstrap")
        assert any(c["id"] == matrix["id"] and c["position"] == 45.0 for c in boot2["continuing"])
        msx_home = json.dumps(get_json(base + "/msx/home.json"))
        assert "The Matrix" in msx_home

        # Manual Fetch subtitles button action fetches EN (OpenSubtitles) + VI (Subdl ZIP)
        res = post_json(f"{base}/tv/api/fetch-subtitles/{matrix['id']}", {})
        assert res["status"] == "saved" and MockProviders.sub_hits == 2
        langs = {s["lang"] for s in res["subtitles"]}
        assert langs == {"en", "vi"}
        assert call(base + f"/media/subtitle/{matrix['id']}/vi.vtt")[2].startswith(b"WEBVTT")

        # Mark watched clears resume position
        post_json(f"{base}/tv/api/watched/video/{matrix['id']}", {"watched": True})
        assert get_json(f"{base}/tv/api/details/{matrix['id']}")["watched"] is True

        # Local Ask AI search works
        ask = post_json(base + "/tv/api/ask", {"question": "Matrix", "history": []})
        assert any(m["id"] == matrix["id"] for m in ask["movies"])

        # Personal sections
        assert get_json(base + "/tv/api/photos")["items"]
        assert get_json(base + "/tv/api/home-videos")["items"]
        assert get_json(base + "/tv/api/folders/home")["items"][0]["kind"] == "clip"
    finally:
        proc.terminate()
        proc.wait(timeout=5)
        mock.shutdown()

print("WebUI (/tv) API, progress sync, AI search, personal media and manual subtitle fetch passed.")
