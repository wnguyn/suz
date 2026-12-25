#!/usr/bin/env python3
"""A tiny in-memory Navidrome/Subsonic server for developing suz offline.

It implements ping, getAlbumList2, getAlbum, getCoverArt, stream and scrobble
with token authentication, procedural PNG cover art and short synthetic WAV
streams. No third-party Python packages are required.

    python3 dev/mock_navidrome.py --port 4533 --user admin --password test
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import math
import struct
import threading
import time
import wave
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

# ---------------------------------------------------------------------------
# Library data

TRACKS_BY_ALBUM = {
    "al-01": ("with all my heart.", "goreshit", 2015, "#f5b8d0", "#9fe3c4", [
        ("the quickest way to the center of the heart", "goreshit", 252),
        ("look at me tenderly", "goreshit", 425),
        ("with all my heart.", "goreshit", 360),
        ("sayonara utsukushii usagi. anata o aishite imasu.", "goreshit", 276),
        ("tsukasa hardcore recorder hits 2008", "goreshit", 174),
        ("otakuIDM", "goreshit", 263),
        ("dreams of falling", "goreshit", 404),
        ("initiation (chapter iv)", "goreshit", 45),
        ("cotton drifting", "goreshit", 311),
        ("daddy can change", "goreshit", 60),
        ("mion (story arc 2)", "goreshit", 255),
        ("when the cicadas cry", "goreshit", 246),
    ]),
    "al-02": ("静焔", "空夜coo:ya", 2005, "#2d3a2b", "#d8d2a6", [
        ("ケティ", "空夜coo:ya", 294),
        ("disposable body", "空夜coo:ya", 261),
        ("ひまわり", "空夜coo:ya", 253),
        ("静焔", "空夜coo:ya", 270),
        ("砂漠", "空夜coo:ya", 265),
        ("希望", "空夜coo:ya", 220),
        ("hungry girl", "空夜coo:ya", 310),
        ("ロータス・イースター", "空夜coo:ya", 198),
        ("きづいてよ。", "空夜coo:ya", 289),
        ("楽園", "空夜coo:ya", 306),
    ]),
    "al-03": ("惨殺!ハードブレイク", "DJ SHARPNEL & V.A.", 2004, "#f3b21a", "#1d1a17", [
        ("ARE YOU READY", "DJ SHARPNEL", 335),
        ("LINUKS", "DJ SHARPNEL", 274),
        ("G.A.B.A.", "DJ SHARPNEL", 175),
        ("RUN AND RUN", "DJ SHARPNEL", 223),
        ("乙女", "DJ SHARPNEL", 122),
        ("W", "DJ SHARPNEL", 415),
        ("PLANETZ", "DJ SHARPNEL", 201),
        ("MAG-BURNER", "DJ SHARPNEL", 221),
        ("Packmaniacs-sp", "M-project", 290),
        ("beautiful synergy", "男子十二楽坊", 313),
        ("KEEPOUT L.S.X", "DJ SHARPNEL", 358),
        ("ITADAKIMASU", "Mugenjou Project", 213),
        ("MOONEARTH", "DJ SHARPNEL", 415),
    ]),
    "al-04": ("サウンドトラック ハイスクール・オーラバスター『REUNION-0 空葬の章』", "空夜coo:ya", 2012, "#1b1b1b", "#c8b273", [
        ("Crimson of Butterfly", "空夜coo:ya", 302),
        ("END OF SILENCE", "空夜coo:ya", 338),
        ("SIiLENT EYES", "空夜coo:ya", 415),
    ]),
    "al-05": ("TOKYO/DEVASTATE", "The Speed Freak", 2015, "#b9a36a", "#2a2018", [
        ("Angry Speedbird", "The Speed Freak", 416),
        ("Boombox", "The Speed Freak", 365),
        ("Kickin Another Ass", "The Speed Freak", 394),
        ("Maximum Frequencies", "The Speed Freak", 394),
        ("Much Higher", "The Speed Freak", 547),
        ("Devastator Mutation", "The Speed Freak", 413),
        ("One Core Night (The Speed Freak Deathwish Rx)", "Radium", 447),
        ("Teratoid Latex Feudalism (The Speed Freak's Sadistical Abu...)", "Grunt", 313),
    ]),
    "al-06": ("GABBERDISCO MEGAMIX", "The Speed Freak", 2002, "#3a1210", "#e5b43b", [
        ("GABBERDISCO MEGAMIX", "Various Artists", 7080),
        ("Gabberdisco (Hardcore mix)", "The Speed Freak", 382),
        ("Smile of the Gabber", "The Speed Freak", 410),
        ("Disco Terror", "The Speed Freak", 355),
        ("Hardcore Feeling", "The Speed Freak", 401),
    ]),
    "al-07": ("Cyclick: 再帰進化論", "DJ SHARPNEL", 2010, "#f6e9ee", "#de3b6c", [
        ("ALERT FOR HIGH DENSITY RAVE", "DJ SHARPNEL", 127),
        ("KTN GTR", "DJ SHARPNEL", 253),
        ("DRRRRRRR!", "DJ SHARPNEL", 301),
        ("GATE OPENERS", "DJ SHARPNEL", 267),
        ("MACAU UNDERGROUND", "DJ SHARPNEL", 246),
        ("SUNDAY EVERYDAY", "DJ SHARPNEL", 213),
        ("DANCE DA DANCE", "DJ SHARPNEL", 259),
        ("N.O.E.in", "DJ SHARPNEL", 208),
        ("HOW MANY NIGHTS FOR XMAS", "DJ SHARPNEL", 217),
        ("AIM BURST", "DJ SHARPNEL", 255),
        ("ENTANGLE NIGHT", "DJ SHARPNEL", 258),
    ]),
    "al-08": ("Upon A Brown ～エルフの死～", "The Sleepwalk", 2008, "#2d3b2f", "#b6ac64", [
        ("Upon A Brown", "The Sleepwalk", 211),
        ("Darya", "The Sleepwalk", 300),
        ("Forest of Loss", "The Sleepwalk", 280),
        ("Elf's Death", "The Sleepwalk", 240),
    ]),
    "al-09": ("The Steepwalk", "The Sleepwalk", 2007, "#d9d2c0", "#3d8f7c", [
        ("The Steepwalk", "The Sleepwalk", 200),
        ("Overgrown", "The Sleepwalk", 245),
        ("Paper Lantern", "The Sleepwalk", 218),
        ("Moss Garden", "The Sleepwalk", 260),
    ]),
    "al-10": ("FANT4STIK SUMMER IN JAPAN", "Various Artists", 2015, "#3ea0ef", "#f4bd2f", [
        ("Epic", "Fant4stik", 204),
        ("Bazooka", "Fant4stik", 310),
        ("Tiger", "Fant4stik", 299),
        ("23 Diamonds", "Billx", 334),
        ("Party Rocket", "Mat Weasel", 284),
        ("Bring back the bass", "Billx", 333),
        ("Gamer", "Floxytek", 258),
        ("The Game", "Guligoo", 364),
        ("DESERT SHOT", "Tanukichi", 274),
    ]),
    "al-11": ("Malice Mizer", "Malice Mizer", 2003, "#2e1f15", "#d49a3a", [
        ("諦観", "Malice Mizer", 251),
        ("Merveilles", "Malice Mizer", 312),
        ("Au Rêve", "Malice Mizer", 229),
        ("Le Ciel", "Malice Mizer", 287),
    ]),
    "al-12": ("CORE REVOLUTION", "SHARPNEL SOUND", 2006, "#5c1e1c", "#e0b043", [
        ("CORE REVOLUTION", "DJ SHARPNEL", 356),
        ("SHARPNEL SOUND", "DJ SHARPNEL", 294),
        ("Trident", "DJ SHARPNEL", 301),
        ("Lost in the Forest", "DJ SHARPNEL", 267),
        ("Snow Scenery", "DJ SHARPNEL", 318),
    ]),
}

# ---------------------------------------------------------------------------
# Procedural artwork


def crc_chunk(kind: bytes, data: bytes) -> bytes:
    chunk = kind + data
    return struct.pack(">I", len(data)) + chunk + struct.pack(">I", zlib.crc32(chunk) & 0xFFFFFFFF)


def png_encode(width: int, height: int, pixels: bytes) -> bytes:
    raw = bytearray()
    stride = width * 3
    for y in range(height):
        raw.append(0)
        raw.extend(pixels[y * stride:(y + 1) * stride])
    return (
        b"\x89PNG\r\n\x1a\n"
        + crc_chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
        + crc_chunk(b"IDAT", zlib.compress(bytes(raw), 6))
        + crc_chunk(b"IEND", b"")
    )


def parse_hex(color: str):
    color = color.lstrip("#")
    return tuple(int(color[i:i + 2], 16) for i in (0, 2, 4))


def make_cover(album_id: str) -> bytes:
    _, _, _, c1, c2, _ = TRACKS_BY_ALBUM[album_id]
    a = parse_hex(c1)
    b = parse_hex(c2)
    seed = int(hashlib.md5(album_id.encode()).hexdigest()[:8], 16)
    n = 360
    w = h = n
    pixels = bytearray(w * h * 3)
    # Some album-specific geometry
    style = seed % 5
    cx = 0.25 + (seed % 50) / 100.0
    cy = 0.3 + ((seed >> 8) % 40) / 100.0
    r = 0.18 + ((seed >> 16) % 20) / 100.0
    for y in range(h):
        fy = y / (h - 1)
        for x in range(w):
            fx = x / (w - 1)
            t = fx * 0.6 + fy * 0.4
            # subtle vignette + banding
            band = ((int((fx * 8 + fy * 3) * 12) % 2) == 0) * 0.06
            tt = max(0.0, min(1.0, t + band - 0.03))
            r0 = int(a[0] * (1 - tt) + b[0] * tt)
            g0 = int(a[1] * (1 - tt) + b[1] * tt)
            b0 = int(a[2] * (1 - tt) + b[2] * tt)
            dx = fx - cx
            dy = fy - cy
            d = math.sqrt(dx * dx + dy * dy)
            if style == 0:
                if abs(d - r) < 0.018 or d < r * 0.45:
                    r0, g0, b0 = b[0], b[1], b[2]
            elif style == 1:
                if ((x // 36) + (y // 36)) % 2 == 0 and abs(fx - 0.5) < 0.33 and abs(fy - 0.5) < 0.33:
                    r0, g0, b0 = int(r0 * 0.25), int(g0 * 0.25), int(b0 * 0.25)
            elif style == 2:
                if abs((fx - 0.5) * 1.6 + (fy - 0.5)) < 0.11:
                    r0, g0, b0 = b[0], b[1], b[2]
                elif abs((fx - 0.5) * 1.6 + (fy - 0.5)) < 0.22:
                    r0, g0, b0 = a[0], a[1], a[2]
            elif style == 3:
                q = math.sin(fx * 16.0 + seed * 0.001) * math.cos(fy * 13.0 + seed * 0.002)
                if q > 0.45:
                    r0, g0, b0 = b[0], b[1], b[2]
                elif q < -0.55:
                    r0, g0, b0 = int(a[0] * 0.5), int(a[1] * 0.5), int(a[2] * 0.5)
            else:
                if (fx - 0.5) ** 2 + (fy - 0.5) ** 2 < 0.12 and (x + y) % 7 < 3:
                    r0, g0, b0 = 245, 242, 230
            # deterministic speckle / grain
            grain = ((x * 73856093) ^ (y * 19349663) ^ seed) & 0xFF
            grain = (grain % 13) - 6
            r0 = max(0, min(255, r0 + grain))
            g0 = max(0, min(255, g0 + grain))
            b0 = max(0, min(255, b0 + grain))
            i = (y * w + x) * 3
            pixels[i] = r0
            pixels[i + 1] = g0
            pixels[i + 2] = b0
    return png_encode(w, h, bytes(pixels))


# ---------------------------------------------------------------------------
# Synthetic audio

_wav_cache: dict[str, bytes] = {}


def make_wav(track_key: str, duration_secs: float = 7.0) -> bytes:
    if track_key in _wav_cache:
        return _wav_cache[track_key]
    seed = int(hashlib.md5(track_key.encode()).hexdigest()[:8], 16)
    base_freq = 110.0 + (seed % 12) * 24.0
    rate = 8000
    frames = int(rate * duration_secs)
    buf = io.BytesIO()
    with wave.open(buf, "wb") as wf:
        wf.setnchannels(1)
        wf.setsampwidth(2)
        wf.setframerate(rate)
        data = bytearray()
        for i in range(frames):
            t = i / rate
            # soft three-note arpeggio with fade-in/out
            step = int(t * 2.0) % 3
            freq = base_freq * [1.0, 1.25, 1.5][step]
            env = min(1.0, t / 0.15) * min(1.0, max(0.0, (duration_secs - t) / 0.25))
            sample = (math.sin(2 * math.pi * freq * t) + 0.35 * math.sin(2 * math.pi * freq * 2 * t + 0.4)) * 0.18 * env
            data.extend(struct.pack("<h", int(sample * 32767)))
        wf.writeframes(bytes(data))
    out = buf.getvalue()
    _wav_cache[track_key] = out
    return out


_covers: dict[str, bytes] = {}
_cover_lock = threading.Lock()


def cover_for(album_id: str) -> bytes:
    with _cover_lock:
        if album_id not in _covers:
            _covers[album_id] = make_cover(album_id)
        return _covers[album_id]


# ---------------------------------------------------------------------------
# Subsonic wire responses


def album_summary(album_id):
    name, artist, year, _, _, tracks = TRACKS_BY_ALBUM[album_id]
    duration = sum(t[2] for t in tracks)
    return {
        "id": album_id,
        "name": name,
        "artist": artist,
        "artistId": "ar-" + album_id,
        "coverArt": "cover-" + album_id,
        "songCount": len(tracks),
        "duration": duration,
        "year": year,
        "created": "2024-01-01T00:00:00Z",
    }


def album_detail(album_id):
    name, artist, year, _, _, tracks = TRACKS_BY_ALBUM[album_id]
    songs = []
    for i, (title, track_artist, duration) in enumerate(tracks, start=1):
        songs.append({
            "id": f"{album_id}-t{i:02d}",
            "parent": album_id,
            "isDir": False,
            "title": title,
            "album": name,
            "artist": track_artist,
            "track": i,
            "discNumber": 1,
            "year": year,
            "duration": duration,
            "coverArt": "cover-" + album_id,
            "suffix": "wav",
            "contentType": "audio/wav",
        })
    out = album_summary(album_id)
    out["song"] = songs
    return out


def find_track(track_id):
    for album_id, (_, _, _, _, _, tracks) in TRACKS_BY_ALBUM.items():
        for i, (title, artist, duration) in enumerate(tracks, start=1):
            if f"{album_id}-t{i:02d}" == track_id:
                return album_id, title, artist, duration
    return None


class Handler(BaseHTTPRequestHandler):
    server_version = "MockNavidrome/1.0"
    user = "admin"
    password = "test"

    def log_message(self, fmt, *args):
        if getattr(self.server, "verbose", False):
            super().log_message(fmt, *args)

    def _send_json(self, payload, status=200):
        body = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _ok(self, extra=None):
        response = {"status": "ok", "version": "1.16.1", "type": "mock", "serverVersion": "0.1"}
        if extra:
            response.update(extra)
        self._send_json({"subsonic-response": response})

    def _fail(self, code, message, status=200):
        self._send_json({
            "subsonic-response": {
                "status": "failed",
                "version": "1.16.1",
                "error": {"code": code, "message": message},
            }
        }, status=status)

    def _auth(self, query):
        user = query.get("u", [""])[0]
        token = query.get("t", [""])[0]
        salt = query.get("s", [""])[0]
        if user != self.user:
            return False
        expected = hashlib.md5((self.password + salt).encode()).hexdigest()
        return token.lower() == expected.lower()

    def do_GET(self):
        parsed = urlparse(self.path)
        path = parsed.path
        query = parse_qs(parsed.query)
        if not path.startswith("/rest/"):
            self.send_response(404)
            self.end_headers()
            return
        endpoint = path[len("/rest/"):]
        if endpoint.endswith(".view"):
            endpoint = endpoint[:-5]
        if not self._auth(query):
            if endpoint in ("ping", "getAlbumList2", "getAlbum", "getCoverArt", "stream", "scrobble"):
                self._fail(40, "Wrong username or password")
            else:
                self._fail(70, "Authentication required")
            return
        try:
            self.route(endpoint, query)
        except BrokenPipeError:
            pass

    def route(self, endpoint, query):
        if endpoint == "ping":
            self._ok()
        elif endpoint == "getAlbumList2":
            size = int(query.get("size", ["500"])[0])
            offset = int(query.get("offset", ["0"])[0])
            offset = max(0, offset)
            ids = list(TRACKS_BY_ALBUM.keys())
            # alphabeticalByName, like Navidrome
            ids.sort(key=lambda a: (TRACKS_BY_ALBUM[a][0].casefold(), TRACKS_BY_ALBUM[a][1].casefold()))
            page = ids[offset:offset + size]
            self._ok({"albumList2": {"album": [album_summary(a) for a in page]}})
        elif endpoint == "getAlbum":
            album_id = query.get("id", [""])[0]
            if album_id not in TRACKS_BY_ALBUM:
                self._fail(70, "Album not found")
                return
            self._ok({"album": album_detail(album_id)})
        elif endpoint == "getCoverArt":
            cover_id = query.get("id", [""])[0]
            album_id = cover_id[6:] if cover_id.startswith("cover-") else cover_id
            if album_id not in TRACKS_BY_ALBUM:
                self._fail(70, "Cover not found")
                return
            data = cover_for(album_id)
            self.send_response(200)
            self.send_header("Content-Type", "image/png")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        elif endpoint == "stream":
            track_id = query.get("id", [""])[0]
            track = find_track(track_id)
            if track is None:
                self._fail(70, "Song not found")
                return
            data = make_wav(track_id)
            self.send_response(200)
            self.send_header("Content-Type", "audio/wav")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        elif endpoint == "scrobble":
            self._ok()
        else:
            self._fail(0, "Unknown endpoint " + endpoint)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, default=4533)
    parser.add_argument("--user", default="admin")
    parser.add_argument("--password", default="test")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--verbose", action="store_true")
    args = parser.parse_args()
    Handler.user = args.user
    Handler.password = args.password
    server = ThreadingHTTPServer((args.host, args.port), Handler)
    server.verbose = args.verbose
    print(f"mock Navidrome listening on http://{args.host}:{args.port} (user {args.user}, password {args.password})", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
