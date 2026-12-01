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
from urllib.error import HTTPError, URLError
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
    allow_inception = False
    allow_arrival = False
    allow_tv = False
    episode_hash_match = False
    episode_sub_hits = 0

    def do_GET(self):
        if self.path.startswith("/lg/ResetDevModeSession.dev"):
            assert parse_qs(urlsplit(self.path).query).get("sessionToken") == ["fixture-lg-token"]
            MockProviders.lg_resets += 1
            data = json.dumps({"result": "success", "errorCode": "200"}).encode()
        elif self.path.startswith("/tmdb/search/movie"):
            q = parse_qs(urlsplit(self.path).query).get("query", [""])[0]
            if "Matrix" in q:
                results = [{"id": 603, "title": "Matrix", "release_date": "1999-03-31"}]
            elif "Crouching" in q:
                results = [{"id": 146, "title": "Crouching Tiger, Hidden Dragon", "release_date": "2000-07-07"}]
            elif "Spirited" in q:
                results = [{"id": 129, "title": "Spirited Away", "release_date": "2001-07-20"}]
            elif "Parasite" in q:
                results = [{"id": 496243, "title": "Parasite", "release_date": "2019-05-30"}]
            elif "Inception" in q and MockProviders.allow_inception:
                results = [{"id": 27205, "title": "Inception", "release_date": "2010-07-16"}]
            elif "Arrival" in q and MockProviders.allow_arrival:
                results = [{"id": 329865, "title": "Arrival", "release_date": "2016-11-11"}]
            else:
                results = []
            data = json.dumps({"results": results}).encode()
        elif self.path.startswith("/tmdb/movie/603"):
            data = json.dumps(
                {
                    "id": 603,
                    "imdb_id": "tt0133093",
                    "title": "The Matrix",
                    "original_title": "The Matrix",
                    "original_language": "en",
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
        elif self.path.startswith("/tmdb/movie/146"):
            data = json.dumps(
                {
                    "id": 146,
                    "imdb_id": "tt0190332",
                    "title": "Crouching Tiger, Hidden Dragon",
                    "original_title": "卧虎藏龙",
                    "original_language": "zh",
                    "overview": "A warrior steals a sword.",
                    "release_date": "2000-07-07",
                    "runtime": 120,
                    "genres": [{"name": "Action"}],
                    "poster_path": "/cthdPoster.jpg",
                    "backdrop_path": None,
                    "credits": {"crew": [{"job": "Director", "name": "Ang Lee"}], "cast": []},
                }
            ).encode()
        elif self.path.startswith("/tmdb/movie/129"):
            data = json.dumps(
                {
                    "id": 129,
                    "imdb_id": "tt0245429",
                    "title": "Spirited Away",
                    "original_title": "千と千尋の神隠し",
                    "original_language": "ja",
                    "overview": "A girl enters a spirit world.",
                    "release_date": "2001-07-20",
                    "runtime": 125,
                    "genres": [{"name": "Animation"}],
                    "poster_path": "/spiritedPoster.jpg",
                    "backdrop_path": None,
                    "credits": {"crew": [{"job": "Director", "name": "Hayao Miyazaki"}], "cast": []},
                }
            ).encode()
        elif self.path.startswith("/tmdb/movie/496243"):
            data = json.dumps(
                {
                    "id": 496243,
                    "imdb_id": "tt6751668",
                    "title": "Parasite",
                    "original_title": "기생충",
                    "original_language": "ko",
                    "overview": "Two families collide.",
                    "release_date": "2019-05-30",
                    "runtime": 132,
                    "genres": [{"name": "Thriller"}],
                    "poster_path": "/parasitePoster.jpg",
                    "backdrop_path": None,
                    "credits": {"crew": [{"job": "Director", "name": "Bong Joon-ho"}], "cast": []},
                }
            ).encode()
        elif self.path.startswith("/tmdb/movie/27205"):
            data = json.dumps(
                {
                    "id": 27205,
                    "imdb_id": "tt1375666",
                    "title": "Inception",
                    "overview": "A dream within a dream.",
                    "release_date": "2010-07-16",
                    "runtime": 148,
                    "genres": [{"name": "Sci-Fi"}],
                    "poster_path": "/inceptionPoster.jpg",
                    "backdrop_path": "/inceptionBackdrop.jpg",
                    "credits": {"crew": [{"job": "Director", "name": "Christopher Nolan"}], "cast": []},
                }
            ).encode()
        elif self.path.startswith("/tmdb/movie/329865"):
            data = json.dumps(
                {
                    "id": 329865,
                    "imdb_id": "tt2543164",
                    "title": "Arrival",
                    "overview": "First contact with aliens.",
                    "release_date": "2016-11-11",
                    "runtime": 116,
                    "genres": [{"name": "Drama"}],
                    "poster_path": "/arrivalPoster.jpg",
                    "backdrop_path": None,
                    "credits": {"crew": [], "cast": []},
                }
            ).encode()
        elif self.path.startswith("/tmdb/search/tv"):
            q = parse_qs(urlsplit(self.path).query).get("query", [""])[0]
            if "Lost" in q and MockProviders.allow_tv:
                results = [
                    {
                        "id": 4607,
                        "name": "Lost",
                        "overview": "Survivors of a plane crash.",
                        "first_air_date": "2004-09-22",
                        "poster_path": "/lostPoster.jpg",
                        "popularity": 60.0,
                    }
                ]
            elif "Marco Polo" in q:
                results = [
                    {
                        "id": 60699,
                        "name": "Marco Polo",
                        "overview": "Netflix epic set in Kublai Khan's court.",
                        "first_air_date": "2014-12-12",
                        "poster_path": "/marcoNetflix.jpg",
                        "popularity": 55.0,
                    },
                    {
                        "id": 99999,
                        "name": "The Adventures of the Young Marco Polo",
                        "overview": "Animated adventures.",
                        "first_air_date": "2013-01-01",
                        "poster_path": "/marcoCartoon.jpg",
                        "popularity": 4.0,
                    },
                ]
            else:
                results = []
            data = json.dumps({"results": results}).encode()
        elif self.path.startswith("/tmdb/tv/60699"):
            data = json.dumps(
                {
                    "id": 60699,
                    "name": "Marco Polo",
                    "original_name": "Marco Polo",
                    "original_language": "en",
                    "overview": "Netflix epic set in Kublai Khan's court.",
                    "first_air_date": "2014-12-12",
                    "genres": [{"name": "Drama"}, {"name": "Action & Adventure"}],
                    "poster_path": "/marcoNetflix.jpg",
                }
            ).encode()
        elif self.path.startswith("/tmdbi/"):
            data = jpeg
        elif self.path.startswith("/os/subtitles"):
            query = parse_qs(urlsplit(self.path).query)
            episode_search = set(query) == {"languages", "moviehash"}
            if episode_search:
                MockProviders.episode_sub_hits += 1
            else:
                MockProviders.sub_hits += 1
            data = json.dumps(
                {
                    "data": [
                        {
                            "attributes": {
                                "language": "en",
                                "moviehash_match": not episode_search or MockProviders.episode_hash_match,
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
    (root / "film/Wuxia").mkdir(parents=True)
    (root / "film/Unmatched").mkdir(parents=True)
    (root / "film/Retry").mkdir(parents=True)
    (root / "film/Embedded").mkdir(parents=True)
    (root / "serie/Lost/Season 01").mkdir(parents=True)
    (root / "photo/Trip").mkdir(parents=True)
    (root / "home").mkdir(parents=True)
    shutil.copy(media / "baseline.mp4", root / "film/Matrix/Matrix (1999).mp4")
    shutil.copy(media / "baseline.mp4", root / "film/Wuxia/Crouching Tiger Hidden Dragon (2000).mp4")
    shutil.copy(media / "baseline.mp4", root / "film/Unmatched/Inception (2010).mp4")
    shutil.copy(media / "baseline.mp4", root / "film/Retry/Arrival (2016).mp4")
    shutil.copy(media / "two-tracks.mkv", root / "film/Embedded/Embedded Demo (2020).mkv")
    shutil.copy(media / "baseline.mp4", root / "serie/Lost/Season 01/Lost - S01E01.mp4")
    shutil.copy(next((media / "Album").glob("*.jpg")), root / "photo/Trip/View.jpg")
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
        "MEDIACAVE_SERIES_DIR": str(root / "serie"),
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
                mv = get_json(base + "/tv/api/movies")["items"]
                sh = get_json(base + "/tv/api/shows")["items"]
                if (
                    any(m["title"] == "The Matrix" for m in boot["recent"])
                    and len(mv) >= 5
                    and len(sh) >= 1
                ):
                    break
            except (URLError, AssertionError):
                pass
            time.sleep(0.15)
        else:
            raise AssertionError("TMDB movie did not appear in /tv/api/bootstrap")

        status, headers, html = call(base + "/tv")
        assert status == 200 and headers.get("cache-control") == "no-store"
        assert "Bui’s Media Cave".encode() in html
        assert b"Pin menu" in html and b"mediacave_rail_pinned" in html

        _, _, settings_html = call(base + "/settings")
        assert b'id="rail"' in settings_html and b"mediacave_rail_pinned" in settings_html
        assert b"#080a0f" in settings_html and b"#f5b53d" in settings_html
        assert b"inset:" not in html and b"inset:" not in settings_html
        assert b"aspect-ratio:" not in html and b"aspect-ratio:" not in settings_html
        assert b"backdrop-filter:" not in html and b"backdrop-filter:" not in settings_html
        assert b"clamp(" not in html and b"clamp(" not in settings_html
        assert b"replaceChildren(" not in settings_html and b"?." not in settings_html and b"Object.fromEntries" not in settings_html
        assert b"handleNativeBack" in settings_html
        assert b".card:hover" not in html
        assert "Next →".encode() in html and b"moviePage" in html
        assert b'<div role="button" class="' in html and b'<button class="card' not in html
        assert b"movieMic" in html
        assert b"tile-details" not in html and b"movie-tile" not in html
        assert b"media-info" in html and b"Probing file" in html
        assert b"save_tv_display" in settings_html and b"s-focused" in settings_html
        tv_disp0 = post_json(base + "/settings/api/get_tv_display", {})
        assert tv_disp0["lg"]["per_page"] == 15 and tv_disp0["shield"]["per_page"] == 24 and tv_disp0["web"]["per_page"] == 24 and tv_disp0["mobile"]["per_page"] == 20
        tv_disp1 = post_json(
            base + "/settings/api/save_tv_display",
            {
                "lg": {"per_page": 10, "scale_percent": 120},
                "shield": {"per_page": 36, "scale_percent": 90},
                "web": {"per_page": 30, "scale_percent": 25},
                "mobile": {"per_page": 12, "scale_percent": 80},
            },
        )
        assert tv_disp1["lg"]["per_page"] == 10 and tv_disp1["shield"]["per_page"] == 36
        assert tv_disp1["web"]["scale_percent"] == 25 and tv_disp1["mobile"] == {"per_page": 12, "scale_percent": 80}
        assert call(base + "/tv/logo.png")[2].startswith(b"\x89PNG")
        assert call(base + "/tv/logo-mark.png")[2].startswith(b"\x89PNG")
        assert call(base + "/tv/icon-192.png")[2].startswith(b"\x89PNG")
        assert call(base + "/tv/icon-512.png")[2].startswith(b"\x89PNG")
        manifest = get_json(base + "/tv/manifest.webmanifest")
        assert manifest["start_url"] == "/tv" and manifest["display"] == "standalone"
        assert b"serviceWorker" in html and b"manifest.webmanifest" in html
        assert b"nplayer-" in html
        assert call(base + "/tv/sw.js")[0] == 200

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
        cthd = next(m for m in movies if m["title"] == "Crouching Tiger, Hidden Dragon")
        inception = next(m for m in movies if m["title"] == "Inception")
        assert matrix["poster"].startswith(base + "/media/poster/")
        assert matrix["han_viet_title"] is None
        assert cthd["original_title"] == "卧虎藏龙"
        assert cthd["original_language"] == "zh"
        assert cthd["han_viet_title"] == "Ngọa Hổ Tàng Long"
        cthd_detail = get_json(f"{base}/tv/api/details/{cthd['id']}")
        assert cthd_detail["han_viet_title"] == "Ngọa Hổ Tàng Long"
        assert "Ngọa Hổ Tàng Long" in json.dumps(get_json(f"{base}/msx/details/{cthd['id']}"), ensure_ascii=False)
        assert inception["poster"] is None

        # Per-movie Fetch TMDB info button fetches info & poster immediately
        MockProviders.allow_inception = True
        tmdb_movie_res = post_json(f"{base}/tv/api/fetch-tmdb/{inception['id']}", {})
        assert tmdb_movie_res["status"] == "saved" and tmdb_movie_res["tmdb_id"] == 27205
        inc_detail = get_json(f"{base}/tv/api/details/{inception['id']}")
        assert inc_detail["tmdb_id"] == 27205
        assert inc_detail["overview"] == "A dream within a dream."
        assert inc_detail["poster"] and call(inc_detail["poster"])[2] == jpeg

        # Settings "Fetch info & posters now" clears negative cache and rescans
        MockProviders.allow_arrival = True
        refresh_res = post_json(base + "/settings/api/fetch_tmdb_now", {})
        assert refresh_res["tmdb_has_key"] is True
        for _ in range(80):
            mv2 = get_json(base + "/tv/api/movies")["items"]
            arr = next((m for m in mv2 if m["title"] == "Arrival"), None)
            if arr and arr["poster"]:
                break
            time.sleep(0.15)
        else:
            raise AssertionError("fetch_tmdb_now did not refresh negatively-cached Arrival movie")

        # Per-show Fetch TMDB info button fetches show info & poster immediately
        shows = get_json(base + "/tv/api/shows")["items"]
        lost = next(s for s in shows if s["title"] == "Lost")
        assert lost["poster"] is None
        MockProviders.allow_tv = True
        tmdb_show_res = post_json(f"{base}/tv/api/shows/{lost['id']}/fetch-tmdb", {})
        assert tmdb_show_res["status"] == "saved" and tmdb_show_res["tmdb_id"] == 4607
        lost_detail = get_json(f"{base}/tv/api/shows/{lost['id']}")
        assert lost_detail["overview"] == "Survivors of a plane crash."
        assert lost_detail["folder_name"] == "Lost"
        assert lost_detail["poster"] and call(lost_detail["poster"])[2] == jpeg

        # Manual TMDB search + explicit override by TMDB ID (TV show & movie)
        tv_search = get_json(base + "/tv/api/tmdb-search?kind=tv&q=Marco+Polo")
        assert tv_search["status"] == "ok" and len(tv_search["results"]) == 2
        assert tv_search["results"][0]["tmdb_id"] == 60699
        assert call(base + tv_search["results"][0]["poster"])[2] == jpeg
        direct_search = get_json(base + "/tv/api/tmdb-search?kind=tv&q=60699")
        assert direct_search["status"] == "ok" and direct_search["results"][0]["title"] == "Marco Polo"
        override_show = post_json(f"{base}/tv/api/shows/{lost['id']}/fetch-tmdb", {"tmdb_id": 60699})
        assert override_show["status"] == "saved" and override_show["tmdb_id"] == 60699
        overridden_show_detail = get_json(f"{base}/tv/api/shows/{lost['id']}")
        assert overridden_show_detail["title"] == "Marco Polo"
        assert overridden_show_detail["overview"] == "Netflix epic set in Kublai Khan's court."
        # Restore Lost auto-match for remaining assertions
        post_json(f"{base}/tv/api/shows/{lost['id']}/fetch-tmdb", {})

        movie_search = get_json(base + "/tv/api/tmdb-search?kind=movie&q=Inception")
        assert movie_search["status"] == "ok" and movie_search["results"][0]["tmdb_id"] == 27205
        override_movie = post_json(f"{base}/tv/api/fetch-tmdb/{inception['id']}", {"tmdb_id": 603})
        assert override_movie["status"] == "saved" and override_movie["tmdb_id"] == 603
        assert get_json(f"{base}/tv/api/details/{inception['id']}")["title"] == "The Matrix"
        # Also verify Japanese Romaji and Korean romanization on TMDB movie details + MSX
        post_json(f"{base}/tv/api/fetch-tmdb/{inception['id']}", {"tmdb_id": 129})
        ja_det = get_json(f"{base}/tv/api/details/{inception['id']}")
        assert ja_det["romanized_title"] == "Sen to Chihiro no Kamikakushi"
        assert ja_det["han_viet_title"] is None
        assert "Sen to Chihiro no Kamikakushi" in json.dumps(get_json(f"{base}/msx/details/{inception['id']}"), ensure_ascii=False)
        post_json(f"{base}/tv/api/fetch-tmdb/{inception['id']}", {"tmdb_id": 496243})
        ko_det = get_json(f"{base}/tv/api/details/{inception['id']}")
        assert ko_det["romanized_title"] == "Gisaengchung"
        assert ko_det["han_viet_title"] is None
        post_json(f"{base}/tv/api/fetch-tmdb/{inception['id']}", {"tmdb_id": 27205})
        assert get_json(f"{base}/tv/api/details/{inception['id']}")["title"] == "Inception"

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

        episode = lost_detail["seasons"][0]["episodes"][0]
        episode_fetch = f"{base}/tv/api/fetch-subtitles/{episode['id']}"
        assert post_json(episode_fetch, {})["status"] == "none_found"
        MockProviders.episode_hash_match = True
        episode_result = post_json(episode_fetch, {})
        assert episode_result["status"] == "saved" and MockProviders.episode_sub_hits == 2
        assert MockProviders.sub_hits == 2
        assert call(episode_result["subtitles"][0]["url"])[2].startswith(b"WEBVTT")

        # Media info runs ffprobe on demand, is cached, and rejects unknown titles
        assert get_json(f"{base}/tv/api/details/{matrix['id']}")["media_info"] is None
        mi = get_json(f"{base}/tv/api/media-info/{matrix['id']}")
        assert mi["video"]["width"] > 0 and mi["video"]["height"] > 0
        assert isinstance(mi["audio"], list) and isinstance(mi["subtitles"], list)
        assert get_json(f"{base}/tv/api/media-info/{matrix['id']}") == mi
        assert get_json(f"{base}/tv/api/details/{matrix['id']}")["media_info"] == mi
        two = get_json(f"{base}/tv/api/media-info/two-tracks")
        assert two["video"]["height"] == 360 and two["video"]["width"] == 640
        assert {a["codec"] for a in two["audio"]} == {"ac3", "dts"}
        assert len(two["subtitles"]) >= 1 and two["subtitles"][0]["language"] == "eng"
        prepare = base + "/tv/api/prepare-subtitle/two-tracks"
        prep_resp = post_json(prepare, {})
        prepared = prep_resp["subtitle"]
        assert prepared["lang"] == "en"
        _, headers, text = call(base + prepared["url"])
        assert {k.lower(): v for k, v in headers.items()}["content-type"].startswith("text/vtt")
        assert text.startswith(b"WEBVTT") and b"-->" in text
        assert post_json(prepare, {})["subtitle"] == prepared
        # Prepared embedded subtitle on a film without sidecars is registered on the detail page
        embedded = next(m for m in movies if m["title"] == "Embedded Demo")
        assert get_json(f"{base}/tv/api/details/{embedded['id']}")["subtitles"] == []
        emb_prep = post_json(f"{base}/tv/api/prepare-subtitle/{embedded['id']}", {})
        assert emb_prep["subtitle"]["lang"] == "en"
        assert any(s["lang"] == "en" and "from video" in s["label"] for s in emb_prep["subtitles"])
        emb_details = get_json(f"{base}/tv/api/details/{embedded['id']}")
        assert any(s["lang"] == "en" and "from video" in s["label"] for s in emb_details["subtitles"])
        assert emb_details["media_info"] is not None
        assert {a["codec"] for a in emb_details["media_info"]["audio"]} == {"ac3", "dts"}
        assert call(f"{base}/media/subtitle/{embedded['id']}/en.vtt")[2].startswith(b"WEBVTT")
        assert post_json(f"{base}/tv/api/prepare-subtitle/{matrix['id']}", {})["subtitle"] is None
        try:
            call(base + "/tv/api/media-info/no-such-movie")
            raise AssertionError("unknown media-info id must fail")
        except HTTPError as err:
            assert err.code == 404

        # Mark watched clears resume position
        post_json(f"{base}/tv/api/watched/video/{matrix['id']}", {"watched": True})
        assert get_json(f"{base}/tv/api/details/{matrix['id']}")["watched"] is True

        # Local Ask AI search works
        ask = post_json(base + "/tv/api/ask", {"question": "Matrix", "history": []})
        assert any(m["id"] == matrix["id"] for m in ask["movies"])

        # Personal sections + photo/video folder thumbnails + photo preview thumb/view + nPlayer same-dir SRT
        photos_items = get_json(base + "/tv/api/photos")["items"]
        assert photos_items
        photo_root_tile = next(x for x in photos_items if x["kind"] == "folder" and x["id"] == "photo")
        assert photo_root_tile["thumb"] and photo_root_tile["thumbs"]
        assert call(photo_root_tile["thumb"])[2].startswith(b"\xff\xd8\xff")
        photo_root = get_json(base + "/tv/api/folders/photo")["items"]
        trip_folder = next(x for x in photo_root if x["kind"] == "folder" and x["title"] == "Trip")
        assert trip_folder["thumb"] and trip_folder["thumbs"]
        assert call(trip_folder["thumb"])[2].startswith(b"\xff\xd8\xff")
        trip_img = next(x for x in get_json(f"{base}/tv/api/folders/{trip_folder['id']}")["items"] if x["kind"] == "image")
        assert call(trip_img["thumb"])[2].startswith(b"\xff\xd8\xff")
        assert call(trip_img["view"])[2].startswith(b"\xff\xd8\xff")
        srt_for_nplayer = call(f"{base}/media/movie/{embedded['id']}.srt")[2]
        assert b"-->" in srt_for_nplayer and not srt_for_nplayer.startswith(b"WEBVTT")
        home_items = get_json(base + "/tv/api/home-videos")["items"]
        assert home_items
        home_folder_tile = next(x for x in home_items if x["kind"] == "folder" and x["id"] == "home")
        assert home_folder_tile["thumb"] and home_folder_tile["thumbs"]
        assert call(home_folder_tile["thumb"])[2].startswith(b"\xff\xd8\xff")
        clip = get_json(base + "/tv/api/folders/home")["items"][0]
        assert clip["kind"] == "clip" and clip["video_url"].endswith(".mp4")
        assert call(clip["video_url"])[2] == (media / "baseline.mp4").read_bytes()

        # Save AI connection (DeepSeek) + verify graceful SIGTERM restart preserves all API & display settings without env vars
        saved_ai = post_json(
            base + "/settings/api/save_ai_connection",
            {"provider": "deepseek", "model": "", "api_key": "persist-ds-key", "revision": 0},
        )
        assert saved_ai["has_key"] is True and saved_ai["provider"] == "deepseek"
        conn_before = post_json(base + "/settings/api/get_connections", {})
        assert conn_before["state_persistent"] is True
    finally:
        proc.terminate()
        proc.wait(timeout=10)

    clean_env = {
        k: v
        for k, v in env.items()
        if not k.startswith("MEDIACAVE_")
        or k in {"MEDIACAVE_FILM_DIR", "MEDIACAVE_SERIES_DIR", "MEDIACAVE_PHOTO_DIR", "MEDIACAVE_HOMEVIDEOS_DIR"}
    }
    proc2 = subprocess.Popen(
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
        env=clean_env,
    )
    try:
        for _ in range(80):
            try:
                conn_after = post_json(base + "/settings/api/get_connections", {})
                break
            except URLError:
                time.sleep(0.1)
        else:
            raise AssertionError("Restarted server did not answer")
        assert conn_after["tmdb_has_key"] is True
        assert conn_after["opensubtitles_has_key"] is True
        assert conn_after["subdl_has_key"] is True
        ai_after = post_json(base + "/settings/api/get_ai_connection", {})
        assert ai_after["provider"] == "deepseek" and ai_after["has_key"] is True
        lg_after = post_json(base + "/settings/api/get_lg_devmode", {})
        assert lg_after["has_token"] is True
        boot_after = get_json(base + "/tv/api/bootstrap")
        assert boot_after["client_display"]["lg"] == {"per_page": 10, "scale_percent": 120}
        assert boot_after["client_display"]["shield"] == {"per_page": 36, "scale_percent": 90}
        assert boot_after["client_display"]["web"] == {"per_page": 30, "scale_percent": 25}
        assert boot_after["client_display"]["mobile"] == {"per_page": 12, "scale_percent": 80}

        # Disconnecting TMDB makes per-movie TMDB fetch report no_key
        post_json(
            base + "/settings/api/save_tmdb",
            {"api_key": "", "revision": conn_after["tmdb_revision"]},
        )
        no_key_res = post_json(f"{base}/tv/api/fetch-tmdb/{inception['id']}", {})
        assert no_key_res["status"] == "no_key"
    finally:
        proc2.terminate()
        proc2.wait(timeout=10)

    # Fresh DB seeded from MEDIACAVE_DEEPSEEK_API_KEY env var
    ai_seed_proc = subprocess.Popen(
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
            root / "ai_seed.sqlite",
        ],
        env={
            **clean_env,
            "MEDIACAVE_DEEPSEEK_API_KEY": "env-ds-key",
        },
    )
    try:
        for _ in range(80):
            try:
                seeded = post_json(base + "/settings/api/get_ai_connection", {})
                break
            except URLError:
                time.sleep(0.1)
        else:
            raise AssertionError("AI env-seeded server did not answer")
        assert seeded["provider"] == "deepseek" and seeded["has_key"] is True
    finally:
        ai_seed_proc.terminate()
        ai_seed_proc.wait(timeout=10)
        mock.shutdown()

print("WebUI (/tv) API, TMDB buttons, persistence across restart, AI search, and subtitle fetch passed.")
