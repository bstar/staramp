#!/usr/bin/env python3
"""Exercise the real HTTPS host with an isolated scan and no display or device."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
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
import time
import uuid
import wave
from urllib.parse import urlsplit


def stream_fixtures(music):
    fixtures = {}
    for ext, mime in [("mp3", "audio/mpeg"), ("aac", "audio/aac"),
                      ("m4a", "audio/mp4"), ("flac", "audio/flac")]:
        path = music / f"private-signal.{ext}"
        # More than a TCP send buffer so a paused reader holds a real transfer.
        duration = "150" if ext == "flac" else "3"
        options = ["-write_id3v2", "1"] if ext == "aac" else []
        subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i",
                        "anoisesrc=r=44100:seed=17", "-t", duration, "-sample_fmt",
                        "s16" if ext == "flac" else "fltp", *options,
                        "-metadata", "artist=Signal", "-metadata", "album=Formats",
                        "-metadata", f"title=Test {ext}", path], check=True)
        fixtures[ext] = (path, mime)
    return fixtures


def check_streams(port, context, request, player, other, fixtures, cue, spans, pid, slow):
    @contextmanager
    def connect(track, device=player, status=200, **headers):
        conn = http.client.HTTPSConnection("127.0.0.1", port, context=context, timeout=20)
        try:
            conn.request("GET", "/v1/streams/" + track, headers={
                "Authorization": "Bearer " + device[0], **headers})
            with conn.getresponse() as response:
                assert response.status == status, (track, response.status)
                assert response.getheader("Cache-Control") == "private, no-store"
                yield response
        finally:
            conn.close()

    def fetch(track, status=200, **headers):
        with connect(track, status=status, **headers) as response:
            data = response.read()
            assert len(data) == int(response.headers["Content-Length"])
            return response.headers, data

    before = [request("queue", tokens=d) for d in (player, other)]
    request("streams/unknown", 404, tokens=player)
    request("streams/../private", 404, tokens=player)
    request("streams/" + spans[0] + "?path=bad", 400, tokens=player)
    request("streams/" + spans[0], 401, tokens=())
    tracks = {row["title"]: row["id"] for row in request("search?q=signal")["items"]}
    for ext, (path, mime) in fixtures.items():
        track = tracks["Test " + ext]
        data = path.read_bytes()
        headers, result = fetch(track)
        assert headers["Content-Type"] == mime and result == data
        assert headers["Accept-Ranges"] == "bytes" and headers["Vary"] == "Accept"
        tag = headers["ETag"]
        assert tag.startswith('"') and tag.endswith('"')
        for spec, start, end in [("7-75", 7, 76), ("-13", len(data)-13, len(data)),
                                 (f"{len(data)-19}-", len(data)-19, len(data)),
                                 (f"{len(data)-1}-{len(data)+5}", len(data)-1, len(data))]:
            h, part = fetch(track, 206, Range="bytes=" + spec, Accept=mime, **{"If-Range": tag})
            assert part == data[start:end] and h["ETag"] == tag
            assert h["Content-Range"] == f"bytes {start}-{end-1}/{len(data)}"
        for spec in ["0-3,6-9", "7-6", "-0", f"{len(data)}-"]:
            h, error = fetch(track, 416, Range="bytes=" + spec)
            assert h["Content-Range"] == f"bytes */{len(data)}"
            assert json.loads(error) == {"error": {"code": "bad_range"}}
        _, error = fetch(track, 406, Accept="audio/unsupported")
        assert json.loads(error)["error"]["code"] == "not_acceptable"
        if ext != "flac":
            assert fetch(track, Range="bytes=13-", **{"If-Range": '"old"'})[1] == data
            wav, converted = fetch(track, Accept="audio/wav")
            assert wav["Content-Type"] == "audio/wav" and wav["ETag"] != tag
            assert converted.startswith(b"RIFF") and len(converted) > 250000
            assert fetch(track, 206, Accept="audio/wav", Range="bytes=45-",
                         **{"If-Range": wav["ETag"]})[1] == converted[45:]
    print("Verified original MP3, ADTS AAC, MP4 AAC and FLAC bytes, ranges, validators and negotiation")

    # Verify converted PCM against an independent decode, including the exact
    # split between adjacent CUE tracks and a format switch during resume.
    with wave.open(str(cue)) as image:
        for track, frames in zip(spans, (44100, 66150)):
            _, part = fetch(track)
            assert part[44:] == image.readframes(frames)
    flac = tracks["Test flac"]
    original = fixtures["flac"][0]
    data = original.read_bytes()
    expected = subprocess.check_output(["ffmpeg", "-v", "error", "-i", original, "-f", "s16le", "-"])
    h, pcm = fetch(flac, Accept="audio/flac;q=0, audio/*")
    assert h["Content-Type"] == "audio/wav" and pcm[44:] == expected
    assert fetch(flac, 206, Range="bytes=-73", Accept="audio/wav",
                 **{"If-Range": h["ETag"]})[1] == pcm[-73:]
    assert fetch(flac, Range="bytes=10-", **{"If-Range": h["ETag"]})[1] == data

    def check_handles(count):
        fds = Path(f"/proc/{pid}/fd")
        if fds.is_dir():
            for _ in range(100):
                if sum(fd.resolve() == original for fd in fds.iterdir()) == count:
                    return
                time.sleep(0.02)
            raise AssertionError(f"expected {count} active stream descriptors")

    with connect(flac, other, 206, Range="bytes=30001-") as b:
        with connect(flac) as a:
            assert a.read(150001) == data[:150001]
            assert b.read(20003) == data[30001:50004]
            check_handles(2)
            tag = a.headers["ETag"]
        check_handles(1)
        assert fetch(flac, 206, Range="bytes=-43")[1] == data[-43:]
        with connect(flac, player, 206, Range="bytes=150001-", **{"If-Range": tag}) as resumed:
            assert b.read(90001) == data[50004:140005]
            assert resumed.read() == data[150001:]
        pos = 140005
        if slow:
            for _ in range(32):
                time.sleep(1)
                assert b.read(131072) == data[pos:pos+131072]
                pos += 131072
        assert b.read() == data[pos:]
    check_handles(0)
    assert before == [request("queue", tokens=d) for d in (player, other)]
    print("Verified PCM and CUE samples, cancellation, reconnect, independent offsets and unchanged queues")

    outside = original.parents[1] / "outside.flac"
    original.rename(outside)
    original.symlink_to(outside)
    request("streams/" + flac, 404, tokens=player)
    original.unlink()
    outside.rename(original)
    # The same size and mtime alone must not allow an old partial response
    # to be joined to a replacement file.
    stat = original.stat()
    replacement = original.with_suffix(".tmp")
    replacement.write_bytes(data[:-1] + bytes([data[-1] ^ 1]))
    os.utime(replacement, ns=(stat.st_atime_ns, stat.st_mtime_ns))
    replacement.replace(original)
    new, full = fetch(flac, Range="bytes=-43", **{"If-Range": tag})
    assert new["ETag"] != tag and full == original.read_bytes()
    with original.open("ab") as changed:
        changed.write(b"changed")
    request("streams/" + flac, 404, tokens=player)


def check_sessions(port, context, request, activity, player, other, remote, silence):
    def discover(device):
        info = request("devices", tokens=device)
        return "sessions/" + info["items"][0]["session_id"], info["device_id"]

    def command(path, device, revision, action, status=200, **args):
        body = dict(revision=revision, action=action, **args)
        return request(path + "/control", status, body, device, "POST")

    @contextmanager
    def audio(device, track):
        conn = http.client.HTTPSConnection("127.0.0.1", port, context=context, timeout=20)
        try:
            conn.request("GET", "/v1/streams/" + track, headers={
                "Authorization": "Bearer " + device[0], "Accept": "audio/wav"})
            with conn.getresponse() as response:
                assert response.status == 200
                with wave.open(response) as pcm:
                    assert pcm.getframerate() == 44100 and pcm.getsampwidth() == 2
                    yield pcm
        finally:
            conn.close()

    own, first_id = discover(player)
    target, second_id = discover(other)
    noise = request("search?q=Test+flac")["items"][0]["id"]
    assert request(own, tokens=player)["revision"] == 2  # earlier PUT /queue
    initial = request(target, tokens=remote)
    assert initial == dict(id=target.split("/")[1], device_id=second_id, revision=1,
                           state="stopped", queue=[], index=0, position_ms=0, volume=60,
                           now_playing_id=None)
    assert command(target, other, 1, "play", 400) == "bad_control"
    request("sessions/missing", 404, tokens=remote)
    assert command(own, player, 1, "pause", 409) == "stale_revision"
    first = command(own, player, 2, "load", queue=[silence, noise], index=1)
    assert first["device_id"] == first_id and first["index"] == 1 and first["revision"] == 3
    second = command(target, other, 1, "load", queue=[silence], index=0)
    assert second == dict(initial, revision=2, queue=[silence], state="paused", now_playing_id=silence)
    assert request("queue", tokens=other) == dict(revision=2, queue=[silence])
    assert request("queue", 409, dict(revision=1, queue=[]), other) == "stale_revision"

    for action, args in [("pause", dict(target=own)), ("volume", dict(volume=101)),
                         ("seek", dict(position_ms=2500)), ("seek", dict(position_ms=-1)),
                         ("load", dict(queue=[silence, "bad"], index=0)),
                         ("load", dict(queue=[silence], index=1))]:
        assert command(target, remote, 2, action, 400, **args) == "bad_control"
    assert command(target, remote, 2, "x" * 17000, 413) == "too_large"
    assert request(target, tokens=other) == second

    # A player and a remote observing the same revision cannot both win.
    with ThreadPoolExecutor(2) as workers:
        attempts = [workers.submit(command, target, device, 2, "volume", (200, 409), volume=v)
                    for device, v in [(other, 15), (remote, 25)]]
        results = [attempt.result() for attempt in attempts]
    assert results.count("stale_revision") == 1
    winner = 1 - results.index("stale_revision")
    second = dict(second, revision=3, volume=[15, 25][winner])
    assert results[winner] == request(target, tokens=other) == second
    print("Verified shared queue revisions, invalid controls and atomic owner/remote conflict")

    command(own, player, 3, "volume", volume=80)
    command(own, player, 4, "seek", position_ms=500)
    with audio(player, noise) as a, audio(other, silence) as b:
        running = command(own, player, 5, "play")
        assert running == dict(first, revision=6, state="playing", volume=80, position_ms=500,
                               now_playing_id=noise)
        assert command(target, other, 3, "play") == dict(second, revision=4, state="playing")
        assert len(a.readframes(22050)) == 44100  # apply the 500 ms seek
        assert any(a.readframes(4410)) and b.readframes(4410) == bytes(8820)
        time.sleep(0.1)
        observed = request(target, tokens=remote)
        assert observed["state"] == "playing" and observed["position_ms"] > 0
        paused = command(target, remote, 4, "pause")
        assert paused["position_ms"] >= observed["position_ms"]
        assert paused == dict(second, revision=5, position_ms=paused["position_ms"])
        assert command(target, other, 4, "play", 409) == "stale_revision"
        before = request(own, tokens=player)
        assert before["position_ms"] > 500
        assert any(a.readframes(4410))
        time.sleep(0.1)
        after = request(own, tokens=player)
        assert after["position_ms"] > before["position_ms"]
        assert after == dict(running, position_ms=after["position_ms"])
        assert request(target, tokens=other) == paused
        assert not activity.exists()
    stopped = command(target, remote, 5, "stop")
    assert stopped == dict(paused, revision=6, state="stopped", position_ms=0, now_playing_id=None)
    request("queue", body=dict(revision=6, queue=[]), tokens=player)
    assert request(own, tokens=player) == dict(initial, id=running["id"], device_id=first_id,
                                               revision=7, volume=80)
    assert request(target, tokens=other) == stopped
    assert not activity.exists()
    print("Verified simultaneous distinct PCM sessions, target-only remote pause and no history writes")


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

    def generate(path, *tags, signal="anullsrc=r=44100:cl=mono"):
        path.parent.mkdir(parents=True, exist_ok=True)
        cmd = ["ffmpeg", "-v", "error", "-f", "lavfi", "-i",
               signal, "-t", "2.5"]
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
    cue = generate(music / "private-disc" / "private.wav", signal="anoisesrc=r=44100:seed=42")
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
    provider = secrets.token_hex(32)
    providers = data / "credentials.toml"
    providers.write_text(f'[listenbrainz]\ntoken = "{provider}"\n[lastfm]\nsession_key = "{provider}"\n')
    providers.chmod(0o600)
    sensitive = [token, provider]
    output = []

    def start(options):
        return subprocess.Popen([*options, "--bind", "127.0.0.1:0"], env=env, stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)

    def stop():
        host.terminate()
        output.extend(host.communicate(timeout=10))

    def manage(*options):
        result = subprocess.run([args.staramp, "devices", *options], env=env,
                                capture_output=True, text=True, timeout=5, check=True)
        output.extend((result.stdout, result.stderr))
        return result.stdout

    def invite(name, grants):
        path = root / "invite"
        manage("pair", "--name", name, "--allow", grants, "--code-file", path)
        assert path.stat().st_mode & 0o777 == 0o600
        code = path.read_text().strip()
        path.unlink()
        sensitive.append(code)
        return code

    host = start(command)
    try:
        port = urlsplit(host.stdout.readline()).port
        assert port, "server failed to start"

        def request(path, status=200, body=None, tokens=(token,), method=None):
            conn = http.client.HTTPSConnection("127.0.0.1", port, context=context, timeout=10)
            try:
                conn.putrequest(method or ("GET" if body is None else "PUT"), "/v1/" + path)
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
                expected = status if isinstance(status, tuple) else (status,)
                assert response.status in expected, (path, response.status)
                assert response.getheader("Cache-Control") == "private, no-store"
                if response.getheader("Content-Type") == "image/png":
                    assert data.startswith(b"\x89PNG")
                    return data
                assert all(s.encode() not in data for s in (*sensitive, "private-", str(root), ".flac", ".wav"))
                result = json.loads(data)
                if response.status != 200:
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
        fixtures = stream_fixtures(music)
        scan()
        assert request("albums/" + night["id"])["artwork_id"] is None
        assert request("tracks/" + ids[1], 404) == "not_found"
        assert request("queue") == {"revision": 3, "queue": ids[:1]}
        assert pages("search?q=noon")[0]["title"] == "Noon"
        print("Verified unchanged and changed rescans, stale cursors, missing art and symlink confinement")

        # Rescanning reopens the activity DB. Isolate device work from it.
        if activity.exists():
            activity.rename(root / "rescan-activity")

        def pair(code, status=200, **extra):
            return request("pair", status, {"code": code, **extra}, (), "POST")

        def enroll(name, grants):
            code = invite(name, grants)
            result = pair(code)
            assert set(result) == {"credential", "device_id", "permissions"}
            assert uuid.UUID(result["device_id"]).version == 4
            assert result["permissions"] == grants.split(",")
            value = result["credential"]
            assert value.startswith("amp1.") and len(value) == 69
            sensitive.append(value)
            assert pair(code, 401) == "unauthorized"
            return (value,)

        db = next(data.rglob("media-devices.sqlite"))
        assert db.stat().st_mode & 0o777 == 0o600
        cancelled = invite("Cancelled", "playback")
        manage("cancel")
        pair(cancelled, 401)
        expired = invite("Expired", "library")
        with sqlite3.connect(db) as connection:
            connection.execute("UPDATE invitation SET created=unixepoch()-300")
        connection.close()
        pair(expired, 401)
        replaced = invite("Old", "library")
        code = invite("Reader", "library")
        pair(replaced, 401)
        pair(code, 400, permissions=["remote-control"])
        request("pair", 400, {"code": code}, (token,), "POST")
        assert code.encode() not in db.read_bytes()

        def race(_):
            conn = http.client.HTTPSConnection("127.0.0.1", port, context=context, timeout=10)
            try:
                conn.request("POST", "/v1/pair", json.dumps({"code": code}),
                             {"Content-Type": "application/json"})
                response = conn.getresponse()
                return response.status, json.loads(response.read())
            finally:
                conn.close()

        with ThreadPoolExecutor(2) as workers:
            results = sorted(workers.map(race, range(2)), key=lambda item: item[0])
        assert [status for status, _ in results] == [200, 401]
        reader = (results[0][1]["credential"],)
        sensitive.extend(reader)
        assert request("albums", tokens=reader)["items"]
        assert request("devices", tokens=reader)["permissions"] == ["library"]
        request("queue", 403, tokens=reader)
        print("Verified owner-selected grants, expiry, replacement, cancellation and single redemption")

        player = enroll("Player", "playback")
        other = enroll("Second", "library,playback")
        remote = enroll("Remote", "remote-control")
        assert len(manage("list").splitlines()) == 4
        me = request("devices", tokens=player)
        assert len(me["items"]) == 1 and me["items"][0]["name"] == "Player"
        own = me["items"][0]["session_id"]
        target = request("devices", tokens=other)["items"][0]["session_id"]
        targets = request("devices", tokens=remote)["items"]
        assert {d["session_id"] for d in targets} == {None, own, target}
        request("albums", 403, tokens=player)
        request("albums", 403, tokens=remote)
        request("queue", 403, tokens=remote)
        request("queue", body={"revision": 1, "queue": ids[:1]}, tokens=player)
        assert request("queue", tokens=other) == {"revision": 1, "queue": []}
        assert request("queue")["revision"] == 3
        stream = "streams/" + ids[0]
        session = "sessions/" + target
        pause = {"revision": 1, "action": "pause"}
        for device in [reader, remote, (token,)]:
            request(stream, 403, tokens=device)
        for device in [reader, player, (token,)]:
            request(session, 403, tokens=device)
            request(session + "/control", 403, pause, device, "POST")
        check_sessions(port, context, request, activity, player, other, remote, ids[0])
        check_streams(port, context, request, player, other, fixtures, cue, spans, host.pid, args.slow_stream)
        assert not activity.exists()
        print("Verified isolated queues, library, playback and named remote session boundaries")

        # Test host intake without ever configuring a real outgoing transport.
        providers.unlink()
        config = data / "config.toml"
        original = config.read_text()
        enabled = original
        for provider_name in ("lastfm", "listenbrainz", "starlisten"):
            enabled = enabled.replace(provider_name + " = false", provider_name + " = true")
        config.write_text(enabled)
        track = pages("search?q=test+flac")[0]
        event = dict(device_id=request("devices", tokens=other)["device_id"],
                     occurrence_id=str(uuid.uuid4()), track_id=track["id"],
                     started_at=int(time.time()) - 200, listened_ms=75000)

        def listen(status=200, who=other, **changes):
            return request("listens", status, {**event, **changes}, who, "POST")

        for device in (reader, remote, (token,), player):
            assert listen(403, device) == "forbidden"
        assert listen(400, occurrence_id=str(uuid.UUID(int=0))) == "bad_request"
        assert listen(400, title="invented") == "bad_request"
        assert listen(404, track_id="missing") == "not_found"
        assert listen(422, track_id=ids[0]) == "ineligible"
        assert listen(422, listened_ms=74999) == "ineligible"
        assert listen(422, started_at=int(time.time()) + 60) == "ineligible"
        # Discard the reply. Confirm the commit independently, then race retries.
        lost = http.client.HTTPSConnection("127.0.0.1", port, context=context, timeout=10)
        lost.request("POST", "/v1/listens", json.dumps(event),
                     {"Authorization": "Bearer " + other[0], "Content-Type": "application/json"})
        assert lost.getresponse().status == 200
        lost.close()
        with sqlite3.connect(activity) as connection:
            [(event_id,)] = connection.execute("SELECT event_id FROM mobile_receipt")
        connection.close()
        expected = dict(device_id=event["device_id"], occurrence_id=event["occurrence_id"],
                        event_id=event_id)
        with ThreadPoolExecutor(4) as workers:
            assert list(workers.map(lambda _: listen(), range(4))) == [expected] * 4
        assert listen(409, listened_ms=75001) == "occurrence_conflict"
        assert listen(409, track_id=ids[0]) == "occurrence_conflict"
        # Verify the actual host worker sees the legacy rows even without credentials.
        deadline = time.monotonic() + 6
        with sqlite3.connect(activity) as connection:
            while connection.execute("SELECT count(*) FROM scrobble_delivery WHERE state='retry'").fetchone()[0] != 2:
                assert time.monotonic() < deadline
                time.sleep(.1)
        connection.close()
        config.write_text(original)
        print("Verified qualified playback-only intake, lost receipt, concurrent retries and conflicts")

        # Ensure a slow request cannot retain permission across revocation.
        pending = http.client.HTTPSConnection("127.0.0.1", port, context=context, timeout=10)
        payload = json.dumps({"revision": 2, "queue": []}).encode()
        pending.putrequest("PUT", "/v1/queue")
        pending.putheader("Content-Type", "application/json")
        pending.putheader("Authorization", "Bearer " + player[0])
        pending.putheader("Content-Length", str(len(payload)))
        pending.endheaders(payload[:-1])
        manage("revoke", me["device_id"])
        pending.send(payload[-1:])
        assert pending.getresponse().status == 401
        pending.close()
        for path in [stream, "devices", "queue", "sessions/" + own]:
            request(path, 401, tokens=player)
        request("sessions/" + own + "/control", 401, pause, player, "POST")
        request("sessions/" + own, 404, tokens=remote)
        remote_id = request("devices", tokens=remote)["device_id"]
        manage("revoke", remote_id)
        request(session + "/control", 401, pause, remote, "POST")

        stop()
        host = start([args.staramp, "serve", "--cert", cert, "--key", key])
        port = urlsplit(host.stdout.readline()).port
        assert port
        request("albums", 401)
        request(stream, 401, tokens=player)
        request(session + "/control", 401, pause, remote, "POST")
        assert request("albums", tokens=reader)["items"]
        new_id = request("devices", tokens=other)["items"][0]["session_id"]
        assert new_id != target
        assert request("sessions/" + new_id, tokens=other)["revision"] == 1
        assert request("queue", tokens=other) == {"revision": 1, "queue": []}
        assert len(manage("list").splitlines()) == 2
        stored = db.read_bytes()
        assert all(value.encode() not in stored for value in sensitive)
        assert listen(401, player, device_id=me["device_id"]) == "unauthorized"
        assert listen() == expected
        with sqlite3.connect(activity) as connection:
            assert connection.execute("SELECT artist,title,listened_ms FROM play_history").fetchall() == [
                ("Signal", "Test flac", 75000)]
            assert connection.execute("SELECT play_count,total_played_ms FROM track_stat").fetchall() == [(1, 75000)]
            assert connection.execute("SELECT provider FROM scrobble_delivery ORDER BY provider").fetchall() == [
                ("lastfm",), ("listenbrainz",), ("starlisten",)]
            assert connection.execute("SELECT event_id FROM starlisten_event").fetchall() == [(event_id,)]
        connection.close()
        print("Verified one history entry and three independent deliveries across restart and settings changes")
        # Race first submissions with all switches off. Removing the track
        # afterwards must not invalidate either of the saved receipts.
        replay_id = str(uuid.uuid4())
        with ThreadPoolExecutor(4) as workers:
            receipts = list(workers.map(lambda _: listen(occurrence_id=replay_id), range(4)))
        assert receipts == [receipts[0]] * 4 and receipts[0]["event_id"] != event_id
        fixtures["flac"][0].unlink()
        scan()
        request("tracks/" + track["id"], 404, tokens=reader)
        assert listen() == expected
        assert listen(occurrence_id=replay_id) == receipts[0]
        with sqlite3.connect(activity) as connection:
            assert connection.execute("SELECT count(*) FROM play_history").fetchone() == (2,)
            assert connection.execute("SELECT count(*) FROM scrobble_delivery").fetchone() == (3,)
        connection.close()
        print("Verified concurrent first submissions, disabled providers and retry after removal")
        print("Verified live and persistent revocation, credential hashes and fresh session IDs")
    finally:
        stop()
        output.extend(path.read_text() for path in data.rglob("*.log"))
        assert all(value not in "".join(output) for value in sensitive)
        print("Verified no invitation, device, legacy or provider secret in host or CLI logs")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--staramp", default="target/debug/staramp")
    parser.add_argument("--slow-stream", action="store_true")
    parser.add_argument("--ssh-host")
    parser.add_argument("--ssh-config")
    with tempfile.TemporaryDirectory(prefix="amp-media-") as temp:
        run(Path(temp), parser.parse_args())
