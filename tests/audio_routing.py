"""On the Shield, send titles whose default audio the built-in player cannot decode to VLC."""

import json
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


def play(movie_id, query):
    request = Request(f"{base}/msx/play/{movie_id}?{query}", data=b"{}",
                      headers={"Content-Type": "application/json"})
    with urlopen(request, timeout=30) as response:
        return json.load(response)["response"]["data"]["action"]


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    library = root / "media"
    library.mkdir()
    shutil.copy(media / "baseline.mp4", library / "aac.mp4")
    shutil.copy(media / "two-tracks.mkv", library / "ac3-and-dts.mkv")
    subprocess.run(
        ["ffmpeg", "-nostdin", "-v", "error", "-i", media / "baseline.mp4",
         "-c:v", "copy", "-c:a", "eac3", library / "eac3.mkv"],
        check=True,
    )
    movies = [
        {"id": name, "title": name, "file": file, "runtime_minutes": 1}
        for name, file in [("aac", "aac.mp4"), ("ac3", "ac3-and-dts.mkv"), ("eac3", "eac3.mkv")]
    ]
    manifest = root / "catalog.json"
    manifest.write_text(json.dumps({"movies": movies, "albums": []}))
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        address = f"127.0.0.1:{sock.getsockname()[1]}"
    base = "http://" + address
    server = subprocess.Popen([
        binary.resolve(), "serve", "--base-url", base, "--listen", address,
        "--media-dir", library, "--catalog", manifest, "--db", root / "db",
    ])
    try:
        for attempt in range(100):
            try:
                urlopen(base + "/msx/menu.json?platform=android", timeout=5).close()
                break
            except URLError:
                if server.poll() is not None or attempt == 99:
                    raise
                time.sleep(0.1)

        shield = "player=html5x&shield=true"
        assert "html5x.html" in play("aac", shield)
        assert "html5x.html" in play("ac3", shield)
        assert "vlc.html" in play("eac3", shield)
        # The LG has no VLC, so it keeps the built-in player.
        assert "html5x.html" in play("eac3", "player=html5x")

        # The /tv web UI reads the same check from prepare-subtitle.
        for movie_id, expected in [("aac", False), ("ac3", False), ("eac3", True)]:
            request = Request(f"{base}/tv/api/prepare-subtitle/{movie_id}", data=b"{}",
                              headers={"Content-Type": "application/json"})
            with urlopen(request, timeout=30) as response:
                assert json.load(response)["unsupported_audio"] is expected, movie_id
            # The Shield asks with shield=true and gets the audio answer at once.
            request = Request(f"{base}/tv/api/prepare-subtitle/{movie_id}?shield=true", data=b"{}",
                              headers={"Content-Type": "application/json"})
            with urlopen(request, timeout=30) as response:
                assert json.load(response)["unsupported_audio"] is expected, movie_id
    finally:
        server.terminate()
        server.wait()

print("Shield audio routing passed.")
