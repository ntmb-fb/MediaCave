"""Browse a catalog larger than the MSX page limit through the playback menus."""

import json
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from urllib.error import URLError
from urllib.request import urlopen

binary, media, fixture = map(Path, sys.argv[1:])


def get(url):
    with urlopen(url, timeout=5) as response:
        return json.load(response)


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    template = json.loads(fixture.read_text())["movies"][0]
    manifest = root / "catalog.json"
    movies = [
        dict(template, id=f"id-{i:04}", title=f"Movie {i:04}") for i in range(1726)
    ]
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
        for label in ("Movies", "Movies in VLC"):
            listing = get(next(item["data"] for item in menu if item["label"] == label))
            assert "1726" in listing["headline"] and len(listing["items"]) < 672
            titles = []
            for group in listing["items"]:
                url = group["action"].removeprefix("content:")
                group_page = get(url)
                assert group_page["template"]["layout"] == "0,0,3,6"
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
        assert get(base + "/msx/movies.json?player=html5x")["items"] == []
    finally:
        server.terminate()
        server.wait(timeout=5)
