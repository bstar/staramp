#!/usr/bin/env python3
"""Check the local native launcher with Sway, grim and wtype in a private session."""
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile
import time

launcher = Path(__file__).resolve().with_name("run-native.sh")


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
        for args, expected in [(["--dock"], "starwm.dock.staramp"), ([], "staramp")]:
            amp = sp.Popen([launcher, *args], cwd=root, env=env, stdin=sp.DEVNULL)
            try:
                def window():
                    tree = json.loads(call("swaymsg", "-rt", "get_tree"))
                    return next((n for n in clients(tree) if n["pid"] == amp.pid), None)

                view = wait_for(window, amp)
                assert view["app_id"] == expected and view["shell"] == "xdg_shell"
                if args:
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
