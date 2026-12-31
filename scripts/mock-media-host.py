#!/usr/bin/env python3
"""Loopback-only star/AMP media v1 fixture. See docs/media-api.md."""
import argparse
import io
import json
import re
import wave
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs


PHONE = "cb230cf7-e6dc-4073-85ba-3f71fc99ff00"
DESKTOP = "d4fec364-9f6c-4290-8b9f-49b55c7eaf6d"
# Public test labels only. All requests originate from the mock phone.
GRANTS = {
    "Bearer fixture-reader": ["library"],
    "Bearer fixture-player": ["playback"],
    "Bearer fixture-phone": ["library", "playback", "remote-control"],
}
DEVICES = [
    {"id": PHONE, "name": "Phone", "session_id": "s_A9v"},
    {"id": DESKTOP, "name": "Desktop", "session_id": "s_T3b"},
]
ALBUMS = [
    {"id": "a_k2Y", "title": "Daylight", "artist": "East Pier", "artwork_id": None},
    {"id": "a_X7p", "title": "Nightfall", "artist": "East Pier", "artwork_id": None},
    {"id": "a_4wR", "title": "Solstice", "artist": "Still Water", "artwork_id": None},
]
CURSORS = [None, "c_Vt4", "c_B7z"]
TRACKS = {
    "t_2Ng": ("a_k2Y", "Dawn"),
    "t_j8M": ("a_X7p", "First Star"),
    "t_4Lq": ("a_X7p", "Moonrise"),
    "t_P6w": ("a_4wR", "Meridian"),
}
DURATION_MS = 3000


def make_audio():
    # Small, deterministic, tag-free PCM with distinguishable byte offsets.
    buffer = io.BytesIO()
    with wave.open(buffer, "wb") as audio:
        audio.setparams((1, 1, 8000, 0, "NONE", "not compressed"))
        audio.writeframes(bytes(124 + i % 9 for i in range(8 * DURATION_MS)))
    return buffer.getvalue()


AUDIO = make_audio()


def new_session(device, queue):
    return dict(id=device["session_id"], device_id=device["id"], revision=1,
                state="paused", queue=queue, index=0, position_ms=0, volume=60)


def control_changes(body):
    """Return a complete validated update or None. Never mutate a live queue here."""
    if not isinstance(body, dict) or type(body.get("revision")) is not int or body["revision"] < 1:
        return None
    action = body.get("action")
    fields = body.keys() - {"action", "revision"}
    if action in ("play", "pause", "stop") and not fields:
        if action == "stop":
            return dict(state="stopped", position_ms=0)
        return dict(state="playing" if action == "play" else "paused")
    if action == "seek" and fields == {"position_ms"}:
        position = body["position_ms"]
        if type(position) is int and 0 <= position < DURATION_MS:
            return dict(position_ms=position)
    if action == "volume" and fields == {"volume"}:
        volume = body["volume"]
        if type(volume) is int and 0 <= volume <= 100:
            return dict(volume=volume)
    if action == "load" and fields == {"queue", "index"}:
        queue, index = body["queue"], body["index"]
        if not isinstance(queue, list) or type(index) is not int or not 0 <= index < len(queue):
            return None
        if all(isinstance(item, str) and item in TRACKS for item in queue):
            return dict(queue=queue, index=index, position_ms=0, state="paused")
    return None


class Media(BaseHTTPRequestHandler):
    def setup(self):
        super().setup()
        self.connection.settimeout(5)

    def log_message(self, *_):
        # Never log request targets, client-controlled text or credentials.
        pass

    def handle(self):
        try:
            super().handle()
        except ConnectionError:
            pass  # The client may cancel an in-flight stream.

    def respond(self, status, body, headers=None):
        media_type = "audio/wav" if isinstance(body, bytes) else "application/json"
        if not isinstance(body, bytes):
            body = json.dumps(body).encode()
        self.send_response_only(status)
        self.send_header("Content-Type", media_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "private, no-store")
        for key, value in (headers or {}).items():
            self.send_header(key, value)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def error(self, status, code, headers=None):
        self.respond(status, {"error": {"code": code}}, headers)

    def send_error(self, code, *args, **kwargs):
        # Replace the standard library's reflected request in HTML errors.
        self.error(code, "bad_request")

    def albums(self, query):
        params = parse_qs(query, keep_blank_values=True)
        if params.keys() - {"limit", "cursor"} or any(len(v) != 1 for v in params.values()):
            return self.error(400, "bad_page")
        limit = params.get("limit", ["25"])[0]
        cursor = params.get("cursor", [None])[0]
        if not re.fullmatch(r"[1-9][0-9]?|100", limit) or cursor not in CURSORS:
            return self.error(400, "bad_page")
        start = CURSORS.index(cursor)
        end = start + int(limit)
        self.respond(200, dict(items=ALBUMS[start:end],
                               next_cursor=CURSORS[end] if end < len(ALBUMS) else None))

    def stream(self, track_id):
        if track_id not in TRACKS:
            return self.error(404, "not_found")
        size = len(AUDIO)
        headers = {"Accept-Ranges": "bytes", "ETag": '"fixture-pcm-v1"'}
        ranges = self.headers.get_all("Range", [])
        if not ranges or self.headers.get("If-Range", headers["ETag"]) != headers["ETag"]:
            return self.respond(200, AUDIO, headers)
        match = re.fullmatch(r"bytes=([0-9]{0,19})-([0-9]{0,19})", ",".join(ranges))
        if match:
            first, last = match.groups()
            if first:
                start = int(first)
                end = min(int(last), size - 1) if last else size - 1
            else:
                start, end = max(0, size - int(last or 0)), size - 1
            if start <= end:
                headers["Content-Range"] = f"bytes {start}-{end}/{size}"
                return self.respond(206, AUDIO[start:end+1], headers)
        headers["Content-Range"] = f"bytes */{size}"
        self.error(416, "bad_range", headers)

    def control(self, session):
        if self.headers.get_content_type() != "application/json":
            return self.error(415, "expected_json")
        length = self.headers.get("Content-Length", "")
        if not re.fullmatch("[0-9]{1,8}", length) or "Transfer-Encoding" in self.headers:
            return self.error(400, "bad_request")
        if int(length) > 16384:
            return self.error(413, "too_large")
        try:
            body = json.loads(self.rfile.read(int(length)).decode())
        except (ValueError, RecursionError):
            return self.error(400, "bad_request")
        changes = control_changes(body)
        if changes is None:
            return self.error(400, "bad_control")
        if body["revision"] != session["revision"]:
            return self.error(409, "stale_revision")
        session.update(changes, revision=session["revision"] + 1)
        self.respond(200, session)

    def route(self):
        auth = self.headers.get_all("Authorization", [])
        scopes = GRANTS.get(auth[0]) if len(auth) == 1 else None
        if not scopes:
            return self.error(401, "unauthorized", {"WWW-Authenticate": "Bearer"})
        path, _, query = self.path.partition("?")
        parts = path.split("/")
        if parts[:2] != ["", "v1"]:
            return self.error(404, "not_found")
        route = parts[2:]
        if query and route != ["albums"]:
            return self.error(400, "bad_request")
        if route and route[0] in ("albums", "tracks") and "library" not in scopes:
            return self.error(403, "forbidden")
        match self.command, route:
            case "GET", ["devices"]:
                targets = [d for d in DEVICES if d["id"] == PHONE or "remote-control" in scopes]
                return self.respond(200, dict(device_id=PHONE, permissions=scopes, items=targets))
            case "GET", ["albums"]:
                return self.albums(query)
            case "GET", ["albums", album_id]:
                for album in ALBUMS:
                    if album["id"] == album_id:
                        ids = [key for key, (aid, _) in TRACKS.items() if aid == album_id]
                        return self.respond(200, dict(album, track_ids=ids))
            case "GET", ["tracks", track_id] if track_id in TRACKS:
                album_id, title = TRACKS[track_id]
                album = next(a for a in ALBUMS if a["id"] == album_id)
                return self.respond(200, dict(id=track_id, title=title, artist=album["artist"],
                                              album_id=album_id, duration_ms=DURATION_MS))
            case "GET", ["streams", track_id]:
                if "playback" not in scopes:
                    return self.error(403, "forbidden")
                return self.stream(track_id)
            case ("GET", ["sessions", sid]) | ("POST", ["sessions", sid, "control"]):
                session = self.server.sessions.get(sid)
                if session is not None:
                    required = "playback" if session["device_id"] == PHONE else "remote-control"
                    if required not in scopes:
                        return self.error(403, "forbidden")
                    if self.command == "POST":
                        return self.control(session)
                    return self.respond(200, session)
        self.error(404, "not_found")

    do_GET = do_POST = route


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=0)
    args = parser.parse_args()
    with HTTPServer(("127.0.0.1", args.port), Media) as host:
        host.sessions = {
            "s_A9v": new_session(DEVICES[0], ["t_j8M", "t_4Lq"]),
            "s_T3b": new_session(DEVICES[1], ["t_P6w"]),
        }
        print(f"http://127.0.0.1:{host.server_port}/v1", flush=True)
        try:
            host.serve_forever()
        except KeyboardInterrupt:
            pass
