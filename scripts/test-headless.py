#!/usr/bin/env python3
"""Exercise the real HTTPS host with an isolated scan and no display or device."""
import argparse
import http.client
import json
import os
from pathlib import Path
import secrets
import sqlite3
import ssl
import subprocess
import sys
import tempfile
from urllib.parse import urlsplit


def run(root, args):
    data = root / "data"
    music = root / "music"
    data.mkdir()
    env = dict(os.environ, STARAMP_DIR=str(data), STARAMP_CONFIG_DIR=str(data),
               XDG_RUNTIME_DIR=str(root / "runtime"), ALSA_CONFIG_PATH=os.devnull,
               DBUS_SESSION_BUS_ADDRESS="unix:path=/nonexistent/staramp-headless")
    for key in ("DISPLAY", "WAYLAND_DISPLAY", "SSH_CONNECTION", "SSH_TTY"):
        env.pop(key, None)

    def scan():
        subprocess.run([args.staramp, "scan", "--force", music], env=env, check=True,
                       stdout=subprocess.DEVNULL)

    def generate(path, *tags):
        path.parent.mkdir(parents=True, exist_ok=True)
        cmd = ["ffmpeg", "-v", "error", "-f", "lavfi", "-i",
               "anullsrc=r=44100:cl=mono", "-t", "2.5"]
        for tag in tags:
            cmd.extend(["-metadata", tag])
        subprocess.run([*cmd, path], check=True)
        return path

    def song(album, number, title):
        return generate(music / ("private-" + album) / f"private-{number}.flac",
                        "artist=East Pier", f"album={album}", f"track={number}", f"title={title}")

    second = song("Nightfall", 2, "Last Star")
    first = song("Nightfall", 1, "First Star")
    song("Daylight", 1, "Sunrise")
    generate(music / "private-shelf" / "private-name - private-title.wav")
    cue = generate(music / "private-disc" / "private.wav")
    cue.with_suffix(".cue").write_text("""PERFORMER "Still Water"
TITLE "Solstice"
FILE "private.wav" WAVE
  TRACK 01 AUDIO
    TITLE "Intro"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Outro"
    INDEX 01 00:01:00
""")
    art = first.parent / "cover.png"
    subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=blue:s=16x16",
                    "-frames:v", "1", art], check=True)
    scan()
    activity = next(data.rglob("activity.sqlite"))
    activity.rename(root / "saved-activity")
    token = secrets.token_hex(32)
    key, cert, credential = (root / name for name in ("key.pem", "cert.pem", "token"))
    subprocess.run(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt",
                    "ec_paramgen_curve:prime256v1", "-nodes", "-days", "1",
                    "-subj", "/CN=localhost", "-addext", "subjectAltName=IP:127.0.0.1",
                    "-keyout", key, "-out", cert], check=True, stderr=subprocess.DEVNULL)
    credential.write_text(token + "\n")
    key.chmod(0o600)
    credential.chmod(0o600)
    command = [args.staramp, "serve", "--token-file", credential, "--cert", cert, "--key", key]
    credential.chmod(0o644)
    insecure = subprocess.run([*command, "--bind", "127.0.0.1:0"], env=env,
                              capture_output=True, timeout=5)
    assert insecure.returncode and b"owner-only" in insecure.stderr
    credential.chmod(0o600)
    for address in ("0.0.0.0:0", "203.0.113.1:0", "[::]:0"):
        rejected = subprocess.run([*command, "--bind", address], env=env, capture_output=True, timeout=5)
        assert rejected.returncode and b"private address" in rejected.stderr
    context = ssl.create_default_context(cafile=str(cert))
    host = subprocess.Popen([*command, "--bind", "127.0.0.1:0"], env=env, stdin=subprocess.DEVNULL,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        port = urlsplit(host.stdout.readline()).port
        assert port, "server failed to start"

        def request(path, status=200, body=None, tokens=(token,)):
            conn = http.client.HTTPSConnection("127.0.0.1", port, context=context, timeout=10)
            try:
                conn.putrequest("GET" if body is None else "PUT", "/v1/" + path)
                for value in tokens:
                    conn.putheader("Authorization", "Bearer " + value)
                payload = None
                if body is not None:
                    payload = json.dumps(body).encode()
                    conn.putheader("Content-Type", "application/json")
                    conn.putheader("Content-Length", str(len(payload)))
                conn.endheaders(payload)
                response = conn.getresponse()
                data = response.read()
                assert response.status == status, (path, response.status)
                assert response.getheader("Cache-Control") == "private, no-store"
                if response.getheader("Content-Type") == "image/png":
                    assert data.startswith(b"\x89PNG")
                    return data
                assert all(s.encode() not in data for s in (token, "private-", str(root), ".flac", ".wav"))
                result = json.loads(data)
                if status != 200:
                    assert list(result) == ["error"]
                    return result["error"]["code"]
                return result
            finally:
                conn.close()

        def pages(path):
            base = path + ("&" if "?" in path else "?") + "limit=1"
            page = request(base)
            rows = []
            while True:
                assert len(page["items"]) == 1
                rows.extend(page["items"])
                assert len(rows) < 20
                if not page["next_cursor"]:
                    return rows
                page = request(base + "&cursor=" + page["next_cursor"])

        for tokens in [(), ("bad",), (token, token)]:
            assert request("albums", 401, tokens=tokens) == "unauthorized"
        assert request("queue", 401, body={}, tokens=()) == "unauthorized"
        for name in ("albums", "tracks", "artists", "artwork"):
            assert request(name + "/private-bad", 404) == "not_found"
        for query in ("limit=0", "limit=101", "limit=1&limit=2", "cursor=bogus"):
            assert request("albums?" + query, 400) == "bad_page"
        print("Verified TLS, bind policy, authorization, invalid IDs and page errors")

        artists = {a["name"]: a["id"] for a in pages("artists")}
        albums = {a["title"]: a for a in pages("albums")}
        assert set(albums) == {"Daylight", "Nightfall", "Solstice", "Unknown album"}
        night = albums["Nightfall"]
        assert albums["Daylight"]["artwork_id"] is None
        assert night["id"] in request("artists/" + artists["East Pier"])["album_ids"]
        assert request("artwork/" + night["artwork_id"])
        tracks = pages("search?q=StAr")
        assert [t["title"] for t in tracks] == ["First Star", "Last Star"]
        assert len(pages("search?q=east+pier")) == 3
        assert not request("search?q=private")["items"]
        ids = [t["id"] for t in tracks]
        assert request("albums/" + night["id"])["track_ids"] == ids
        assert request("tracks/" + ids[0])["duration_ms"] == 2500
        spans = request("albums/" + albums["Solstice"]["id"])["track_ids"]
        assert len(set(spans)) == 2
        assert [request("tracks/" + i)["title"] for i in spans] == ["Intro", "Outro"]
        assert not activity.exists()
        print("Verified paged artists, albums, search, exact track duration, CUE order and private labels")

        assert request("queue") == {"revision": 1, "queue": []}
        saved = request("queue", body={"revision": 1, "queue": ids})
        assert saved == {"revision": 2, "queue": ids}
        assert request("queue", 409, {"revision": 1, "queue": []}) == "stale_revision"
        assert request("queue", 404, {"revision": 2, "queue": [ids[0], "bad"]}) == "not_found"
        assert request("queue", 413, {"queue": ["a" * 17000]}) == "too_large"
        assert request("queue") == saved
        if args.ssh_host:
            client = [sys.executable, "scripts/test-ssh-pcm.py", "--staramp", args.staramp,
                      "--ssh-host", args.ssh_host]
            if args.ssh_config:
                client.extend(["--ssh-config", args.ssh_config])
            subprocess.run(client, check=True, timeout=180)
            assert request("queue") == saved
        print("Verified atomic queue updates and stale, invalid and oversized requests")

        cursor = request("albums?limit=1")["next_cursor"]
        assert request("artists?cursor=" + cursor, 400) == "bad_page"
        search_cursor = request("search?q=star&limit=1")["next_cursor"]
        assert request("search?q=east&cursor=" + search_cursor, 400) == "bad_page"
        # Simulate a scanner paused between committed batches. Clients must
        # not see partial data or lose their place in the previous snapshot.
        index = sqlite3.connect(next(data.rglob("index.sqlite")))
        with index:
            index.execute("UPDATE scan_state SET generation=generation+1, phase=1")
            index.execute("UPDATE track SET title='unfinished' WHERE title='First Star'")
        index.close()
        assert request("albums?cursor=" + cursor)["items"]
        assert pages("search?q=star") == tracks
        scan()
        assert request("albums?cursor=" + cursor, 400) == "bad_page"
        assert pages("search?q=star") == tracks and request("queue") == saved
        outside = root / "outside.png"
        art.rename(outside)
        assert request("artwork/" + night["artwork_id"], 404) == "not_found"
        art.symlink_to(outside)
        assert request("artwork/" + night["artwork_id"], 404) == "not_found"
        art.unlink()
        second.unlink()
        song("Daylight", 2, "Noon")
        scan()
        assert request("albums/" + night["id"])["artwork_id"] is None
        assert request("tracks/" + ids[1], 404) == "not_found"
        assert request("queue") == {"revision": 3, "queue": ids[:1]}
        assert pages("search?q=noon")[0]["title"] == "Noon"
        print("Verified unchanged and changed rescans, stale cursors, missing art and symlink confinement")
    finally:
        host.terminate()
        stdout, stderr = host.communicate(timeout=10)
        assert token not in stdout + stderr


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--staramp", default="target/debug/staramp")
    parser.add_argument("--ssh-host")
    parser.add_argument("--ssh-config")
    with tempfile.TemporaryDirectory(prefix="amp-media-") as temp:
        run(Path(temp), parser.parse_args())
