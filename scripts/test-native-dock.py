#!/usr/bin/env python3
"""Check the local native launcher with Sway, grim and wtype in a private session."""
import argparse
import wave
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--launcher", type=Path, default=Path(__file__).with_name("run-native.sh"))
parser.add_argument("--starfold", type=Path, help="also exercise F2 using this native STAR/FOLD")
args = parser.parse_args()
launcher = args.launcher.resolve()


def wait_for(check, process):
    for _ in range(160):
        if process.poll() is not None:
            raise RuntimeError(f"{process.args} exited with {process.returncode}")
        if result := check():
            return result
        time.sleep(.05)
    raise TimeoutError(f"waiting for {process.args} at line {check.__code__.co_firstlineno}")


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=4)
        except sp.TimeoutExpired:
            process.kill()
            process.wait()


def clients(node):
    if node.get("app_id"):
        yield node
    for child in node["nodes"] + node["floating_nodes"]:
        yield from clients(child)


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    env = dict(PATH=os.environ["PATH"], LANG="C.UTF-8", HOME=tmp,
               XDG_RUNTIME_DIR=tmp, XDG_DATA_HOME=tmp, XDG_CONFIG_HOME=tmp,
               XDG_CACHE_HOME=tmp, XDG_STATE_HOME=tmp, STARAMP_DIR=tmp+"/amp",
               STARAMP_CONFIG_DIR=tmp+"/config", WLR_BACKENDS="headless",
               WLR_RENDERER="pixman", WLR_HEADLESS_OUTPUTS="1",
               DBUS_SESSION_BUS_ADDRESS="unix:path="+tmp+"/absent",
               PULSE_SERVER="unix:"+tmp+"/absent", PIPEWIRE_REMOTE=tmp+"/absent",
               ALSA_CONFIG_PATH=tmp+"/alsa.conf")
    (root/"alsa.conf").write_text("pcm.!default { type null }\n")
    (root/"config").mkdir()
    (root/"music").mkdir()
    (root/"config/config.toml").write_text("library_root = "+json.dumps(tmp+"/music")+"\n")
    if args.starfold:
        picker = root / ".local/bin/starfold"
        picker.parent.mkdir(parents=True)
        picker.symlink_to(args.starfold.resolve(strict=True))
        inbox = root / "review folder"
        album = inbox / "Artist" / "Album"
        album.mkdir(parents=True)
        with wave.open(str(album / "01 - track.wav"), "wb") as audio:
            audio.setparams((1, 2, 44100, 0, "NONE", "not compressed"))
            audio.writeframes(bytes(8820))
    # A 730px right dock reserves one pixel for its divider.
    (root/"sway.conf").write_text("xwayland disable\ndefault_border none\n"
                                  "output HEADLESS-1 mode 729x2084\nseat seat0 fallback true\n")

    def call(*args):
        return sp.check_output(args, cwd=root, env=env, timeout=5)

    def frame():
        time.sleep(.5)
        return call("grim", "-t", "ppm", "-")

    def fold():
        call("wtype", "-M", "alt", "-s", "80", "-k", "1", "-s", "80", "-m", "alt")

    sway = sp.Popen(["sway", "-c", "sway.conf"], cwd=root, env=env, stdin=sp.DEVNULL)
    try:
        env["SWAYSOCK"] = str(wait_for(lambda: next(root.glob("sway-ipc*.sock"), None), sway))
        env["WAYLAND_DISPLAY"] = wait_for(
            lambda: next((p.name for p in root.glob("wayland-*") if p.is_socket()), None), sway)
        if args.starfold:
            def windows():
                return list(clients(json.loads(call("swaymsg", "-rt", "get_tree"))))

            # No configured staging root. The picker starts in the launch directory.
            amp = sp.Popen([launcher], cwd=inbox, env=env, stdin=sp.DEVNULL)
            try:
                wait_for(lambda: len(windows()) == 1, amp)
                for cancel in (True, False):
                    time.sleep(.6)
                    call("wtype", "-s", "200", "-k", "F2")
                    picker = wait_for(lambda: next((n for n in windows()
                        if n["pid"] != amp.pid), None), amp)
                    assert "fold" in picker["app_id"].lower()
                    time.sleep(.4)
                    if cancel:
                        call("wtype", "-s", "200", "-k", "Escape")
                        wait_for(lambda: len(windows()) == 1, amp)
                        assert not (root / "amp/imports.sqlite").exists()
                        time.sleep(.3)
                    else:
                        call("wtype", "-M", "ctrl", "-s", "200", "-k", "Return", "-m", "ctrl")
                        wait_for(lambda: len([w for w in windows() if w["app_id"] == "staramp"]) == 2, amp)
                        assert (root / "amp/imports.sqlite").is_file()
                        assert any(w["pid"] == amp.pid for w in windows())
                        review = next(w for w in windows() if w["pid"] != amp.pid and w["app_id"] == "staramp")
                        call("swaymsg", f"[con_id={review['id']}] kill")
                        wait_for(lambda: len(windows()) == 1, amp)
                        assert windows()[0]["pid"] == amp.pid
                        print("PASS native F2, cancel, choose folder, close review")
            finally:
                stop(amp)
        for options, expected in [(["--dock"], "starwm.dock.staramp"), ([], "staramp")]:
            amp = sp.Popen([launcher, *options], cwd=root, env=env, stdin=sp.DEVNULL)
            try:
                def window():
                    tree = json.loads(call("swaymsg", "-rt", "get_tree"))
                    return next((n for n in clients(tree) if n["pid"] == amp.pid), None)

                view = wait_for(window, amp)
                assert view["app_id"] == expected and view["shell"] == "xdg_shell"
                if options:
                    assert (view["rect"]["width"], view["rect"]["height"]) == (729, 2084)
                    opened = frame()
                    fold()
                    assert frame() != opened
                    fold()
                    assert frame() == opened
                # A small configure used to leave the previous buffer frozen.
                # Exercise both sides of the width and height cutoffs, then
                # restore the dock and verify that its controls still work.
                for size in ("719x480", "586x2124", "576x900", "575x900", "800x359", "364x230", "729x2084"):
                    call("swaymsg", "output HEADLESS-1 mode " + size)
                    opened = frame()
                    fold()
                    assert frame() != opened, (expected, size, "fold did not repaint")
                    fold()
                    assert frame() == opened, (expected, size, "restore changed geometry")
                    assert amp.poll() is None and window()["app_id"] == expected
                print("PASS", expected)
            finally:
                stop(amp)
    finally:
        stop(sway)
