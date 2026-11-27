"""Check the release smoke server using the imported, disposable Test Film fixture."""

import json
import sys
import time
from pathlib import Path
from urllib.parse import urlsplit
from urllib.request import Request, urlopen

base, source = sys.argv[1:]


def request(path, data=None, headers=None):
    body = json.dumps(data).encode() if data is not None else None
    with urlopen(
        Request(
            base + path,
            data=body,
            headers=headers or {"Content-Type": "application/json"},
        ),
        timeout=5,
    ) as response:
        return response.status, response.read()


def play(player):
    _, raw = request(f"/msx/play/{movie_id}?player={player}", {})
    return json.loads(raw)["response"]["data"]


for platform in ("android", "firetv"):
    menu = json.loads(request("/msx/menu.json?platform=" + platform)[1])["menu"]
    assert [item["label"] for item in menu] == ["Movies", "Movies in VLC", "Photos"]


for _ in range(100):
    items = json.loads(request("/msx/movies.json?player=html5x")[1])["items"]
    matches = [item for item in items if item["title"] == "Test Film"]
    if matches:
        break
    time.sleep(0.1)
else:
    raise RuntimeError("The imported movie did not appear in the LG subtitle menu")
movie_id = matches[0]["action"].split("/play/")[1].split("?")[0]
assert len(matches) == 1 and movie_id.startswith("film-")
lg = play("html5x")["data"]["properties"]
labels = {k.split(":")[2] for k in lg if k.startswith("html5x:subtitle:")}
assert labels == {"da", "en", "vi"}, labels
for language in labels:
    assert request(f"/media/subtitle/{movie_id}/{language}.vtt")[1].startswith(
        b"WEBVTT"
    )
request(
    urlsplit(lg["trigger:stop"].split("accurate:")[1]).path,
    {"video": {"data": {"position": 18.5, "duration": 60}}},
)
vlc = play("vlc")["data"]
assert vlc["launch"]["extra"]["position"] == 18500
status, chunk = request(
    urlsplit(vlc["launch"]["uri"]).path, headers={"Range": "bytes=128-255"}
)
with Path(source).open("rb") as video:
    video.seek(128)
    assert status == 206 and chunk == video.read(128)
assert (
    request(
        vlc["resultPath"],
        {
            "event": "app:result",
            "id": vlc["launch"]["id"],
            "code": -1,
            "extra": {"extra_position": 32345, "extra_duration": 60000},
        },
    )[0]
    == 204
)
assert play("html5x")["data"]["properties"]["resume:position"] == "32"
print(
    "Imported movie verified: three LG subtitle languages, original bytes, and LG → VLC → LG resume."
)
