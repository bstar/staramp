#!/usr/bin/env python3
"""Black-box v1 client against a fresh loopback mock for every test."""
from http.client import HTTPConnection
import json
from pathlib import Path
import re
import subprocess
import sys
import unittest
from urllib.parse import urlencode, urlsplit

ROOT = Path(__file__).resolve().parents[1]
SAMPLE = json.loads((ROOT / "testdata/media-v1.json").read_text())


class Client(unittest.TestCase):
    def setUp(self):
        self.host = subprocess.Popen(
            [sys.executable, ROOT / "scripts/mock-media-host.py"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        self.addCleanup(self.shutdown)
        self.base = urlsplit(self.host.stdout.readline().strip())
        self.assertEqual((self.base.hostname, self.base.path), ("127.0.0.1", "/v1"))

    def shutdown(self):
        self.host.terminate()
        out, err = self.host.communicate(timeout=5)
        self.assertEqual((out, err), ("", ""), "unexpected mock logging")

    def request(self, path, *, role="phone", body=None, status=200, **headers):
        if role:
            headers["Authorization"] = f"Bearer fixture-{role}"
        if body is not None:
            headers["Content-Type"] = "application/json"
            body = json.dumps(body)
        connection = HTTPConnection(self.base.hostname, self.base.port, timeout=5)
        try:
            connection.request("GET" if body is None else "POST", self.base.path + path, body, headers)
            response = connection.getresponse()
            data = response.read()
            self.assertEqual(response.status, status)
            self.assertEqual(len(data), int(response.headers["Content-Length"]))
            self.assertEqual(response.headers["Cache-Control"], "private, no-store")
            self.assertFalse({"location", "content-disposition"} &
                             {name.lower() for name in response.headers})
            self.assertNotIn("private-marker", str(response.headers))
            if status == 416:
                self.assertEqual(response.headers["Content-Range"], "bytes */24044")
            if response.headers["Content-Type"] == "audio/wav":
                return response.headers, data
            self.assertEqual(response.headers["Content-Type"], "application/json")
            value = json.loads(data)
            # The synthetic tags have no slashes. Check decoded values, even on errors.
            self.assertNotRegex(json.dumps(value), r'[/\\]|fixture-|private-marker|"path"|"uri"')
            if status >= 400:
                self.assertEqual(set(value), {"error"})
                self.assertEqual(set(value["error"]), {"code"})
            return value
        finally:
            connection.close()

    def test_documented_examples(self):
        doc = (ROOT / "docs/media-api.md").read_text()
        examples = re.findall(r"```json\n(.*?)\n```", doc, re.DOTALL)
        occurrence = dict(device_id=SAMPLE["devices"]["device_id"],
                          occurrence_id="73293c04-d26d-4aec-83b7-f32f413c8576")
        listen = dict(occurrence, track_id="t_example", started_at=1796000000, listened_ms=90000)
        receipt = dict(occurrence, event_id="03aa888c-f518-4651-9b9a-0432324a7000")
        self.assertEqual([json.loads(example) for example in examples],
                         [SAMPLE["pages"][0], SAMPLE["track"], SAMPLE["session"],
                          SAMPLE["seek"], listen, receipt])
        for key, value in SAMPLE["stream"].items():
            self.assertIn(f"{key}: {value}\n", doc)

    def test_browse_stream_seek_and_observe(self):
        pages = []
        params = {"limit": 1}
        while True:
            page = self.request("/albums?" + urlencode(params))
            self.assertLess(len(pages), len(SAMPLE["pages"]), "pagination did not terminate")
            pages.append(page)
            if page["next_cursor"] is None:
                break
            params["cursor"] = page["next_cursor"]
        self.assertEqual(pages, SAMPLE["pages"])
        album = self.request("/albums/" + pages[1]["items"][0]["id"])
        self.assertEqual(album, SAMPLE["album"])
        track = self.request("/tracks/" + album["track_ids"][0])
        self.assertEqual(track, SAMPLE["track"])
        devices = self.request("/devices")
        self.assertEqual(devices, SAMPLE["devices"])
        local = next(d for d in devices["items"] if d["id"] == devices["device_id"])
        target = "/sessions/" + local["session_id"]
        before = self.request(target)
        self.assertEqual(before, SAMPLE["session"])
        self.assertEqual(before["queue"][before["index"]], track["id"])

        stream = "/streams/" + track["id"]
        _, audio = self.request(stream)
        headers, part = self.request(stream, Range="bytes=10044-10059", status=206)
        self.assertEqual({k: headers[k] for k in SAMPLE["stream"]}, SAMPLE["stream"])
        self.assertEqual(part, audio[10044:10060])
        self.assertEqual(self.request(target), before)
        control = target + "/control"
        self.assertEqual(self.request(control, body=SAMPLE["seek"]), SAMPLE["after_seek"])
        self.assertEqual(self.request(control, body=SAMPLE["seek"], status=409), SAMPLE["conflict"])
        self.assertEqual(self.request(target), SAMPLE["after_seek"])

    def test_range_resume(self):
        path = "/streams/t_j8M"
        headers, audio = self.request(path)
        self.assertEqual(audio[:4], b"RIFF")
        self.assertEqual(len(audio), 24044)
        for span in ("24036-", "-8", "24036-99999"):
            _, tail = self.request(path, Range="bytes=" + span, status=206,
                                   **{"If-Range": headers["ETag"]})
            self.assertEqual(tail, audio[-8:])
        _, restart = self.request(path, Range="bytes=20-", **{"If-Range": '"old"'})
        self.assertEqual(restart, audio)
        for span in ("24044-", "50-10", "-0", "1-2,5-6"):
            self.request(path, Range="bytes=" + span, status=416)

    def test_permissions_and_target_isolation(self):
        mine, other = "/sessions/s_A9v", "/sessions/s_T3b"
        self.request("/devices", role=None, status=401)
        self.request("/albums", role="unknown", status=401)
        self.request("/albums", role="reader")
        self.request("/streams/t_j8M", role="reader", status=403)
        self.request(mine + "/control", role="reader", body=SAMPLE["seek"], status=403)
        self.request("/tracks/t_j8M", role="player", status=403)
        self.request("/streams/t_j8M", role="player")
        self.request(other, role="player", status=403)
        command = {"action": "play", "revision": 1}
        self.request(other + "/control", role="player", body=command, status=403)
        playing = self.request(other + "/control", body=command)
        self.assertEqual(playing["state"], "playing")
        self.assertEqual(self.request(other), playing)
        self.assertEqual(self.request(mine, role="player"), SAMPLE["session"])

    def test_queue_and_transport(self):
        path = "/sessions/s_A9v"
        state = self.request(path, role="player")
        queue = ["t_P6w", "t_2Ng"]
        for command, changes in [
            (dict(action="load", queue=queue, index=1), dict(queue=queue, index=1)),
            (dict(action="play"), dict(state="playing")),
            (dict(action="volume", volume=0), dict(volume=0)),
            (dict(action="seek", position_ms=2999), dict(position_ms=2999)),
            (dict(action="pause"), dict(state="paused")),
            (dict(action="stop"), dict(state="stopped", position_ms=0)),
        ]:
            command["revision"] = state["revision"]
            state.update(changes, revision=state["revision"] + 1)
            self.assertEqual(self.request(path + "/control", role="player", body=command), state)
            self.assertEqual(self.request(path), state)

    def test_bad_inputs_are_private_and_atomic(self):
        for path in ("/albums?limit=0", "/albums?limit=101", "/albums?cursor=private-marker",
                     "/albums?limit=1&limit=2", "/albums?path=%2Fprivate-marker"):
            self.request(path, status=400)
        for path in ("/tracks/%2Fprivate-marker", "/streams/unknown", "/albums/missing",
                     "/sessions/missing", "/../private-marker"):
            self.request(path, status=404)
        for body in (dict(SAMPLE["seek"], position_ms=3000), dict(SAMPLE["seek"], position_ms=-1),
                     dict(SAMPLE["seek"], position_ms=True), dict(SAMPLE["seek"], revision=True),
                     dict(SAMPLE["seek"], path="/private-marker"),
                     dict(action="load", revision=1, queue=["/private-marker"], index=0)):
            self.request("/sessions/s_A9v/control", body=body, status=400)
        self.request("/sessions/s_A9v/control", body={"action": "x" * 16384}, status=413)
        self.assertEqual(self.request("/sessions/s_A9v"), SAMPLE["session"])


if __name__ == "__main__":
    unittest.main()
