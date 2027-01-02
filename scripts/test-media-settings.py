#!/usr/bin/env python3
"""Exercise the actual graphical Settings panel and HTTPS host in a disposable library."""
import argparse
from contextlib import closing, ExitStack
import http.client
import json
import os
from pathlib import Path
import re
import secrets
import socket
import sqlite3
import ssl
import subprocess
import tempfile
import time
import uuid


def wait_for(probe):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        result = probe()
        if result:
            return result
        time.sleep(.05)
    raise AssertionError("condition timed out")


class Window:
    def __init__(self, process, path):
        self.process = process
        wait_for(path.is_socket)
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(8)
        self.sock.connect(str(path))
        self.reader = self.sock.makefile("rb")
        self.send(type="hello", version=1, client="settings-test",
                  viewport=dict(columns=120, rows=52, width=1200, height=1040, generation=1))
        self.serial = 0
        self.scene = ""
        self.until("settings:player")
        self.keys("char:,")
        self.until("Media Server")
        self.keys("end", "enter")
        self.until("MEDIA SERVER")

    def send(self, **message):
        self.sock.sendall(json.dumps(message).encode() + b"\n")

    def receive(self):
        msg = json.loads(self.reader.readline())
        if msg["type"] == "scene":
            self.scene = json.dumps(msg["scene"], ensure_ascii=False)
            self.revision = msg["scene"]["revision"]
        return msg

    def until(self, text):
        deadline = time.monotonic() + 10
        while text not in self.scene:
            assert time.monotonic() < deadline, f"Missing {text}"
            self.receive()

    def keys(self, *codes):
        for code in codes:
            self.serial += 1
            self.send(type="input", id=self.serial, revision=self.revision, generation=1,
                      input=dict(kind="key", code=code, modifiers=0))
            while True:
                msg = self.receive()
                if msg["type"] == "ack":
                    assert msg["id"] == self.serial and msg["accepted"]
                    self.scene = ""
                    break

    def choose(self, index):
        self.keys("home", *(["down"] * index), "enter")

    def invite(self):
        self.until("Start pairing")
        self.choose(6)
        self.until("One-time code")
        parts = re.findall(r'"([0-9a-f]{32})"', self.scene)
        assert len(parts) == 2
        return "".join(parts)

    def close(self):
        self.reader.close()
        self.sock.close()
        self.process.terminate()
        self.process.wait(timeout=8)


def run(root, stack, binary, tls=None):
    data, music, runtime = (root / name for name in ("data", "music", "run"))
    for path in (data, music, runtime):
        path.mkdir(mode=0o700)
    (root / "alsa.conf").write_text("pcm.!default { type null }\n")
    env = dict(os.environ, STARAMP_DIR=str(data), STARAMP_CONFIG_DIR=str(data),
               HOME=str(root), XDG_RUNTIME_DIR=str(runtime), ALSA_CONFIG_PATH=str(root / "alsa.conf"),
               DBUS_SESSION_BUS_ADDRESS="unix:path=/nonexistent/staramp-settings")
    for name in ("SSH_CONNECTION", "SSH_TTY", "DISPLAY", "WAYLAND_DISPLAY"):
        env.pop(name, None)
    subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "anullsrc=r=44100:cl=mono",
                    "-t", "600", "-metadata", "artist=Pier", "-metadata", "album=Nightfall",
                    "-metadata", "title=Signal", music / "song.flac"], check=True)
    subprocess.run(["ffmpeg", "-v", "error", "-i", music / "song.flac", "-c", "copy",
                    "-metadata", "title=Transit", music / "two.flac"], check=True)
    busy = stack.enter_context(socket.socket())
    busy.bind(("127.0.0.1", 0))
    busy.listen()
    port = busy.getsockname()[1]
    address = f"127.0.0.1:{port}"
    url = "https://" + address
    (data / "config.toml").write_text(f'library_root = "{music}"\n[media_server]\nbind = "{address}"\n')
    canary = secrets.token_hex(24)
    credentials = data / "credentials.toml"
    credentials.write_text(f'[listenbrainz]\ntoken = "{canary}"\n')
    credentials.chmod(0o600)
    subprocess.run([binary, "scan", "--force", music], env=env, check=True, stdout=subprocess.DEVNULL)

    def launch(*args):
        process = subprocess.Popen([binary, *args], env=env, stdin=subprocess.DEVNULL,
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        def cleanup():
            if process.poll() is None:
                process.kill()
                process.wait()
        stack.callback(cleanup)
        return process

    def window(name):
        return Window(launch("--graphical-server", name), runtime / "staramp/graphical" / (name + ".sock"))

    owner = window("first")
    owner.until("Off")
    assert not list(data.glob("media-tls-*"))
    if tls:
        # The offline dev shell can use a disposable pre-generated loopback identity.
        directory = data / "media-tls-127.0.0.1"
        directory.mkdir(mode=0o700)
        for name in ("host.pem", "host.key"):
            (directory / name).write_bytes((tls / name).read_bytes())
            (directory / name).chmod(0o600)
    owner.choose(0)
    owner.until("Port busy")
    owner.until("Retry hosting")
    busy.close()
    owner.choose(2)
    owner.until(url)
    owner.until("Online")
    print("Default off, busy port, retry and private address verified", flush=True)
    cert = data / "media-tls-127.0.0.1/host.pem"
    context = ssl.create_default_context(cafile=str(cert))

    def request(path, expected, token=None, body=None):
        conn = http.client.HTTPSConnection("127.0.0.1", port, timeout=5, context=context)
        headers = {"Content-Type": "application/json"}
        if token:
            headers["Authorization"] = "Bearer " + token
        try:
            conn.request("GET" if body is None else "POST", "/v1/" + path,
                         None if body is None else json.dumps(body), headers)
            response = conn.getresponse()
            assert response.status == expected, (path, response.status)
            raw = response.read()
            assert canary.encode() not in raw
            return json.loads(raw)
        finally:
            conn.close()

    db = data / "media-devices.sqlite"
    code = owner.invite()
    owner.choose(2)
    owner.until("Start pairing")
    request("pair", 401, body={"code": code})
    code = owner.invite()
    with closing(sqlite3.connect(db)) as connection, connection:
        connection.execute("UPDATE invitation SET created=unixepoch()-300")
    owner.until("Start pairing")
    request("pair", 401, body={"code": code})
    print("Cancelled and expired invitations rejected", flush=True)
    owner.choose(2)
    owner.keys("char:T", "char:a", "char:b", "enter")
    owner.until("Tab")
    code = owner.invite()
    paired = request("pair", 200, body={"code": code})
    token = paired["credential"]
    assert paired["permissions"] == ["library"]
    owner.until("Revoke access")
    owner.until(paired["device_id"][:8])
    assert token not in owner.scene and canary not in owner.scene and code[:32] not in owner.scene
    albums = request("albums", 200, token)["items"]
    assert albums[0]["title"] == "Nightfall"
    assert request("albums/" + albums[0]["id"], 200, token)["track_ids"]
    assert "desktop" not in request("devices", 200, token)
    request("queue", 403, token)
    request("sessions/s_other/control", 403, token, {})
    print("Library-only pairing, album, denied playback/control and device listing verified", flush=True)

    def generation():
        with closing(sqlite3.connect(db)) as connection, connection:
            return connection.execute("SELECT generation FROM hosting").fetchone()[0]

    original = generation()
    second = window("second")
    second.until(url)
    second.until("Tab")
    second.until("Active in last minute")
    second.until("Revoke access")
    assert generation() == original
    pending = owner.invite()
    second.until("Code issued in another window")
    assert pending[:32] not in second.scene and pending[32:] not in second.scene
    second.choose(2)
    owner.until("Start pairing")
    request("pair", 401, body={"code": pending})
    second.close()
    request("albums", 200, token)
    owner.close()
    owner = window("restart")
    owner.until(url)
    owner.until("Tab")
    request("albums", 200, token)
    assert generation() != original
    owner.keys("end", "enter")
    owner.until("Confirm revoke")
    owner.keys("enter")
    owner.until("Paired devices")
    assert "Revoke access" not in owner.scene
    request("albums", 401, token)
    print("Shared host, restart, persistent grants and live revocation verified", flush=True)

    # Exercise each permission switch independently of the safe defaults.
    owner.choose(3)
    owner.choose(4)
    owner.choose(5)
    other = request("pair", 200, body={"code": owner.invite()})
    assert other["permissions"] == ["playback", "remote-control"]
    request("albums", 403, other["credential"])
    phone = other["credential"]
    inventory = request("devices", 200, phone)
    desktop = inventory["desktop"]
    assert desktop["name"] and desktop["id"] != inventory["device_id"]
    target = "sessions/" + desktop["session_id"]
    request(target + "/handoff", 403, phone, {})
    local = "sessions/" + inventory["items"][0]["session_id"]
    silent = request(local, 200, phone)
    assert silent["state"] == "stopped"
    baseline = request(target, 200, phone)
    assert baseline["device_id"] == desktop["id"] and baseline["count"] == 2
    assert baseline["id"] == desktop["session_id"]
    assert set(baseline) == {"id", "device_id", "state", "position", "count", "revision"}

    def status():
        return json.loads(subprocess.check_output([binary, "ctl", "status"], env=env, timeout=5))

    def control(previous, action, expected=200):
        return request(target + "/control", expected, phone,
                       {"revision": previous["revision"], "action": action})

    wrong_owner = target.rsplit("_", 1)[0] + "_00000000-0000-0000-0000-000000000000"
    request(wrong_owner + "/control", 404, phone, {"revision": baseline["revision"], "action": "play"})
    control(baseline, "stop", 400)
    playing = control(baseline, "play")
    assert playing["state"] == status()["state"] == "playing"
    first = status()["trackId"]
    paused = control(playing, "pause")
    assert paused["state"] == status()["state"] == "paused"
    assert paused["position"] == playing["position"] == 1
    assert control(playing, "next", 409)["error"]["code"] == "stale_revision"
    assert request(target, 200, phone) == paused
    advanced = control(paused, "next")
    assert advanced["position"] == status()["index"] == 2
    control(paused, "next", 409)
    assert request(target, 200, phone) == advanced
    assert advanced["state"] == status()["state"] == "playing"
    assert status()["trackId"] != first
    assert request(local, 200, phone) == silent
    subprocess.run([binary, "ctl", "stop"], env=env, check=True, stdout=subprocess.DEVNULL)
    wait_for(lambda: status()["state"] == "stopped")
    control(advanced, "play", 409)
    with closing(sqlite3.connect(next(data.rglob("activity.sqlite")))) as activity:
        assert activity.execute("SELECT count(*) FROM mobile_receipt").fetchone() == (0,)
        assert activity.execute("SELECT count(*) FROM scrobble_delivery").fetchone() == (0,)
    print("Desktop alone played, paused and advanced. Stale commands rejected, no mirrored listens.", flush=True)
    owner.until("Revoke access")
    owner.keys("end", "enter")
    owner.until("Confirm revoke")
    owner.keys("enter")
    owner.until("Paired devices")
    request("queue", 401, other["credential"])
    control(advanced, "play", 401)
    print("Explicit playback and control grants verified without library access", flush=True)

    owner.choose(4)
    owner.choose(5)
    grant = request("pair", 200, body={"code": owner.invite()})
    mobile = grant["credential"]
    remote = request("devices", 200, mobile)["desktop"]
    route = "sessions/" + remote["session_id"]

    def transfer(snapshot, kind, **params):
        data = dict(operation=str(uuid.uuid4()), revision=snapshot["revision"],
                    action=dict(type=kind, **params))
        result = request(route + "/handoff", 200, mobile, data)
        if kind != "preview":
            # Drop the first acknowledgement, and repeat the identical operation.
            assert request(route + "/handoff", 200, mobile, data) == result
            assert request(route, 200, mobile)["revision"] == result["revision"]
        return result

    def credit():
        with closing(sqlite3.connect(next(data.rglob("activity.sqlite")))) as activity:
            return activity.execute("SELECT coalesce(sum(play_count),0) FROM track_stat").fetchone()[0]

    before_credit = credit()
    album = request("albums/" + albums[0]["id"], 200, mobile)
    tracks = album["track_ids"] + album["track_ids"][:1]
    clock = dict(started_at=int(time.time()) - 255, listened_ms=21000, credited=False,
                 occurrence_id=str(uuid.uuid4()))
    current = request(route, 200, mobile)
    invalid = dict(type="give", queue=tracks, index=len(tracks), playing=True, position_ms=3000, clock=clock)
    command = dict(operation=str(uuid.uuid4()), revision=current["revision"], action=invalid)
    request(route + "/handoff", 400, mobile, command)
    assert request(route, 200, mobile) == current
    for round_trip in range(3):
        playing = round_trip == 1
        if playing:
            clock["listened_ms"] = 239900
        saved = dict(queue=tracks, index=2, playing=playing, position_ms=37500, clock=clock)
        previous = current
        current = transfer(current, "give", **saved)
        stale = dict(operation=str(uuid.uuid4()), revision=previous["revision"], action={"type":"take"})
        request(route + "/handoff", 409, mobile, stale)
        assert request(route, 200, mobile) == current
        assert current["position"] == 3
        if playing:
            wait_for(lambda: credit() == before_credit + 1)
        else:
            assert abs(status()["position"] - 37.5) < 2, status()
        preview = transfer(current, "preview")["handoff"]
        assert preview["queue"] == tracks and preview["index"] == 2
        time.sleep(.35)
        current = transfer(current, "take")
        assert current["state"] == status()["state"] == "stopped"
        receipt = current["handoff"]
        assert receipt["playing"] == playing
        assert receipt["clock"]["occurrence_id"] == clock["occurrence_id"]
        assert receipt["clock"]["listened_ms"] >= clock["listened_ms"]
        assert receipt["clock"]["credited"] == (round_trip >= 1)
        clock = receipt["clock"]
        assert credit() == before_credit + int(round_trip >= 1)
    print("PASS transfers before and after qualification, lost acknowledgements and one play", flush=True)
    owner.until("Revoke access")
    owner.keys("end", "enter")
    owner.until("Confirm revoke")
    owner.keys("enter")
    owner.until("Paired devices")

    owner.keys("escape", "char: ")
    wait_for(lambda: status()["state"] == "playing" and status()["position"] > 0)
    owner.keys("char:,", "end", "enter")
    owner.until(url)
    before = status()
    owner.choose(0)
    owner.until("Off")

    def stopped():
        with socket.socket() as sock:
            return sock.connect_ex(("127.0.0.1", port)) != 0

    wait_for(stopped)
    wait_for(lambda: status()["position"] > before["position"])
    after = status()
    assert after["state"] == "playing" and after["trackId"] == before["trackId"]
    owner.close()
    print("Disable closed listener while the same local track advanced", flush=True)
    owner = window("off")
    owner.until("Off")
    assert stopped()
    server = launch("serve", "--bind", address, "--cert", cert, "--key", cert.with_name("host.key"))
    owner.until("Online · headless")
    owner.until(url)
    request("albums", 401)
    owner.choose(0)
    owner.until("Off")
    assert server.wait(timeout=5) == 0 and stopped()
    owner.close()
    for path in data.rglob("*.log"):
        log = path.read_text()
        assert all(value not in log for value in (code[:32], code[32:], token, other["credential"], canary))
    print("Persistent off, headless reuse and shutdown, redacted logs verified", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--staramp", default="target/debug/staramp")
    parser.add_argument("--tls-fixture", type=Path, help="Disposable host.pem and host.key for 127.0.0.1")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="amp-ui-") as temporary, ExitStack() as cleanup:
        run(Path(temporary), cleanup, args.staramp, args.tls_fixture)
