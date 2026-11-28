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


lg_menu = json.loads(request("/msx/menu.json?platform=webos")[1])["menu"]
assert [item["label"] for item in lg_menu] == ["Home", "Movies", "Photos", "Ask MediaCave"]
lg_movies = json.loads(request(lg_menu[1]["data"].removeprefix(base))[1])["items"]
assert {"Baseline", "Two Tracks"} <= {item["title"] for item in lg_movies}

for platform in ("android", "firetv"):
    menu = json.loads(request("/msx/menu.json?platform=" + platform)[1])["menu"]
    assert [item["label"] for item in menu] == ["Home", "Movies", "Movies in VLC", "Photos", "Ask MediaCave"]

    movies = json.loads(request(menu[1]["data"].removeprefix(base))[1])["items"]
    baseline = next(item for item in movies if item["title"] == "Baseline")
    details = json.loads(
        request(baseline["action"].removeprefix("content:" + base))[1]
    )["pages"][0]["items"]
    payload = json.loads(
        request(details[0]["action"].removeprefix("execute:" + base), {})[1]
    )["response"]["data"]
    assert (
        "html5x.html" in payload["action"]
        and payload["data"]["properties"]["button:content:action"]
        == "panel:request:player:options"
    )
    assert details[3]["label"] == "Play in VLC"

for _ in range(100):
    items = json.loads(request("/msx/movies.json?player=html5x")[1])["items"]
    matches = [item for item in items if item["title"] == "Test Film"]
    if matches:
        break
    time.sleep(0.1)
else:
    raise RuntimeError("The imported movie did not appear in the LG subtitle menu")
assert matches[0]["action"].startswith("content:")
detail_url = urlsplit(matches[0]["action"].removeprefix("content:"))
movie_id = detail_url.path.rsplit("/", 1)[1]
buttons = json.loads(request(detail_url.path + "?" + detail_url.query)[1])["pages"][0][
    "items"
]
assert buttons[0]["action"].endswith(f"/msx/play/{movie_id}?player=html5x")
assert buttons[1]["label"] == "Media info"
summary = next(item["text"] for item in buttons if "text" in item)
assert "{ico:msx-white:high-quality}" in summary and "H.264" in summary
assert "{ico:msx-white:volume-up}" in summary and "DTS" in summary and "Dolby Digital" in summary
assert "{ico:msx-white:subtitles}" in summary
tracks = json.loads(
    request(urlsplit(buttons[1]["action"].removeprefix("content:")).path)[1]
)["items"]
assert any("Dolby Digital" in row["title"] for row in tracks)
assert any("DTS" in row["title"] for row in tracks)
assert any("English" in row["title"] and "Subtitle" in row["title"] for row in tracks)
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
home = json.loads(request(lg_menu[0]["data"].removeprefix(base))[1])["pages"][0]["items"]
feature = next(item for item in home if item.get("label") == "Resume")
assert feature["action"].endswith(f"/msx/play/{movie_id}?player=html5x")
assert any(item.get("imageLabel") == "Test Film" and "progress" in item for item in home)
print(
    "Imported movie verified: three LG subtitle languages, original bytes, and LG → VLC → LG resume."
)
