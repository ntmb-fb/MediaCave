import json
import math
import re
import time
from queue import Empty, SimpleQueue
from urllib.parse import parse_qs, urlsplit, urlunsplit
from urllib.request import Request, urlopen

import xbmc


class Player(xbmc.Player):
    def __init__(self):
        super().__init__()
        self.events = SimpleQueue()

    def onAVStarted(self):
        self.events.put("start")

    def onPlayBackPaused(self):
        self.events.put("pause")

    def onPlayBackStopped(self):
        self.events.put("stop")

    def onPlayBackEnded(self):
        self.events.put("end")

    def onPlayBackError(self):
        self.events.put("stop")


class Playback:
    def __init__(self, source, endpoint, resume):
        self.source = source
        self.endpoint = endpoint
        self.position = resume
        self.duration = 0.0
        self.last_saved = None
        self.next_report = 0.0
        self.seek_pending_until = 0.0

    @classmethod
    def from_url(cls, source):
        url = urlsplit(source)
        if url.scheme not in ("http", "https") or not url.hostname or url.username is not None:
            return None
        movie = re.fullmatch(r"/media/movie/([A-Za-z0-9_-]{1,64})\.(mkv|mp4|m4v|webm)", url.path)
        if not movie:
            return None
        params = parse_qs(url.query)
        session = params.get("mediacave_session", [""])[0]
        resume = params.get("mediacave_resume", ["0"])[0]
        if not re.fullmatch(r"[a-f0-9]{32}", session) or not re.fullmatch(r"[0-9]{1,15}", resume):
            return None
        endpoint = urlunsplit((url.scheme, url.netloc, "/msx/progress/{}/{}".format(movie[1], session), "", ""))
        return cls(source, endpoint, int(resume) / 1000.0)

    def sample(self, player):
        try:
            if player.getPlayingFile() != self.source:
                return
            duration = player.getTotalTime()
            position = player.getTime()
        except RuntimeError:
            return
        if math.isfinite(duration) and duration > 0:
            self.duration = duration
        if time.monotonic() >= self.seek_pending_until and math.isfinite(position) and position >= 0:
            self.position = position

    def report(self, ended=False):
        if self.duration <= 0 or (self.position == self.last_saved and not ended):
            return
        payload = {"video": {"data": {
            "position": self.position, "duration": self.duration, "ended": ended,
        }}}
        request = Request(self.endpoint, data=json.dumps(payload).encode("utf-8"),
                          headers={"Content-Type": "application/json"})
        try:
            with urlopen(request, timeout=2):
                self.last_saved = self.position
        except OSError:
            xbmc.log("MediaCave Resume: could not save playback position", xbmc.LOGWARNING)


def active_playback(player):
    try:
        if not player.isPlayingVideo():
            return None
        entry = Playback.from_url(player.getPlayingFile())
        if entry and entry.position:
            entry.seek_pending_until = time.monotonic() + 1.5
            try:
                player.seekTime(entry.position)
            except RuntimeError:
                entry.seek_pending_until = 0.0
                xbmc.log("MediaCave Resume: Kodi could not seek to the saved position", xbmc.LOGWARNING)
        return entry
    except (RuntimeError, ValueError):
        return None


def run():
    monitor = xbmc.Monitor()
    player = Player()
    playback = active_playback(player)
    while not monitor.waitForAbort(0.5):
        while True:
            try:
                event = player.events.get_nowait()
            except Empty:
                break
            if event == "start":
                if playback:
                    playback.report()
                playback = active_playback(player)
            elif playback and event == "pause":
                playback.sample(player)
                playback.report()
            elif playback and event in ("stop", "end"):
                playback.report(ended=event == "end")
                playback = None
        if playback:
            playback.sample(player)
            if time.monotonic() >= playback.next_report:
                playback.next_report = time.monotonic() + 5
                playback.report()
    if playback:
        playback.report()


if __name__ == "__main__":
    run()
