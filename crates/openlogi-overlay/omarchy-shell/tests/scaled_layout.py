"""Exercise the plugin's real Wayland window at the minimum Large-ring size."""

import argparse
import asyncio
import base64
from contextlib import asynccontextmanager
import json
import math
import os
from pathlib import Path
import re
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
ICON_DIR = HERE.parents[2] / "openlogi-ui" / "action-icons"
LOGICAL_SIZE = 400
TIMEOUT = 5


def compile_pointer(runtime, protocol):
    header = runtime / "virtual-pointer.h"
    code = runtime / "virtual-pointer.c"
    executable = runtime / "virtual-pointer"
    for mode, target in [("client-header", header), ("private-code", code)]:
        subprocess.run(["wayland-scanner", mode, protocol, target], check=True, timeout=TIMEOUT)
    flags = subprocess.check_output(
        ["pkg-config", "--cflags", "--libs", "wayland-client"], text=True, timeout=TIMEOUT
    ).split()
    subprocess.run(
        ["cc", "-I", runtime, HERE / "virtual-pointer.c", code, "-o", executable, *flags],
        check=True, timeout=TIMEOUT,
    )
    return executable


def presentation():
    def icon(name):
        data = base64.b64encode((ICON_DIR / f"{name}.svg").read_bytes()).decode()
        return f"data:image/svg+xml;base64,{data}"

    labels = [
        ("Copy", "copy"), ("Search", "search"), ("Paste without formatting", "clipboard-paste"),
        ("Screenshot", "camera"), ("Save", "save"), ("Cut", "scissors"),
        ("Back", "arrow-left"), ("Settings", "settings"),
    ]
    slots = []
    for index, (label, glyph) in enumerate(labels):
        x = round(math.sin(index * math.pi / 4), 6)
        y = round(-math.cos(index * math.pi / 4), 6)
        anchor_x = 200 + x * (102 if y == 0 else 133)
        anchor_y = 163 if y == 0 else 200 + y * 133
        width = min(160, anchor_x - 4 if x < 0 else 396 - anchor_x if x > 0 else 160)
        slots.append({
            "index": index, "x": x, "y": y, "label": label, "icon": icon(glyph),
            "preview": {
                "left": anchor_x - (width if x < 0 else width / 2 if x == 0 else 0),
                "top": anchor_y - (46 if y <= 0 else 0),
                "width": width,
                "horizontal": "before" if x < 0 else "after" if x > 0 else "centred",
                "vertical": "after" if y > 0 else "before",
            },
        })
    return {
        "version": 2, "cursor": {"x": 2, "y": 398}, "diameter": LOGICAL_SIZE,
        "preview_height": 46, "radius": 96, "slot_size": 54, "selected_slot_size": 62,
        "glyph_size": 24, "selected_glyph_size": 26, "dead_zone": 16, "cancel_glyph_size": 16,
        "cancel_icon": icon("x"), "slots": slots,
    }


@asynccontextmanager
async def process(*args, **kwargs):
    child = await asyncio.create_subprocess_exec(*args, **kwargs)
    try:
        yield child
    finally:
        if child.returncode is None:
            child.terminate()
            try:
                await asyncio.wait_for(child.wait(), TIMEOUT)
            except TimeoutError:
                child.kill()
                await child.wait()


async def wait_for_socket(path, child):
    async with asyncio.timeout(TIMEOUT):
        while not path.is_socket():
            if child.returncode is not None:
                raise RuntimeError(f"{path.name}: process exited with status {child.returncode}")
            await asyncio.sleep(0.025)


async def hyprland_request(reader, writer, scale):
    physical_size = round(LOGICAL_SIZE * scale)
    responses = {
        "j/monitors": [{
            "id": 0, "name": "HEADLESS-1", "description": "Headless",
            "width": physical_size, "height": physical_size, "refreshRate": 60,
            "x": 0, "y": 0, "scale": scale, "transform": 0, "focused": True,
            "activeWorkspace": {"id": 1, "name": "1"},
            "specialWorkspace": {"id": 0, "name": ""}, "reserved": [0, 0, 0, 0],
            "disabled": False,
        }],
        "j/workspaces": [{"id": 1, "name": "1", "monitor": "HEADLESS-1", "monitorID": 0}],
        "j/clients": [],
    }
    try:
        command = (await asyncio.wait_for(reader.read(4096), TIMEOUT)).decode().strip()
        writer.write(json.dumps(responses.get(command, {})).encode())
        await writer.drain()
    finally:
        writer.close()


async def hyprland_events(reader, writer):
    try:
        await reader.read()  # Keep the event socket open until Quickshell disconnects.
    finally:
        writer.close()


async def expect(reader, data, context):
    try:
        receive = reader.readexactly(len(data)) if data else reader.read(1)
        received = await asyncio.wait_for(receive, TIMEOUT)
    except TimeoutError as error:
        raise AssertionError(f"{context}: no {data!r} within {TIMEOUT}s") from error
    assert received == data, f"{context}: expected {data!r}, got {received!r}"


async def check_probe(ring_socket, version, reply):
    reader, writer = await asyncio.wait_for(asyncio.open_unix_connection(ring_socket), TIMEOUT)
    try:
        writer.write(json.dumps({"version": version, "probe": True}).encode() + b"\n")
        await writer.drain()
        try:
            await expect(reader, reply, f"probe protocol version {version}")
        except asyncio.IncompleteReadError as error:
            raise AssertionError(f"probe closed before returning {reply!r}") from error
        if reply:
            await expect(reader, b"", "probe closes its connection")
    finally:
        writer.close()
        await writer.wait_closed()


async def check_slots(pointer, ring_socket, screenshot, env):
    async def input_event(command):
        pointer.stdin.write(f"{command}\n".encode())
        await pointer.stdin.drain()
        await expect(pointer.stdout, b"ok\n", command)

    frame = presentation()

    @asynccontextmanager
    async def show():
        reader, writer = await asyncio.wait_for(asyncio.open_unix_connection(ring_socket), TIMEOUT)
        try:
            writer.write(json.dumps(frame).encode() + b"\n")
            await writer.drain()
            await expect(reader, b"r", "ring mapped")
            yield reader
        finally:
            writer.close()
            await writer.wait_closed()

    await expect(pointer.stdout, b"ready\n", "virtual seat")
    for slot in frame["slots"]:
        index = slot["index"]
        await input_event(f"move {frame['cursor']['x']} {frame['cursor']['y']} {LOGICAL_SIZE}")
        async with show() as reader:
            if index == 0:
                await check_probe(ring_socket, 2, b"p")
            try:
                event = await asyncio.wait_for(reader.read(1), 0.1)
            except TimeoutError:
                pass
            else:
                raise AssertionError(f"stationary corner cursor emitted {event!r}")
            # At the minimum the panel clamps to the output center on both axes.
            center = LOGICAL_SIZE / 2
            # Aim on both sides of the visible slot, crossing the dead zone
            # in between so each movement must send its own hover.
            for distance, reply in (
                (frame["radius"] / 2, str(index).encode()),
                (0, b"n"),
                (frame["radius"] + frame["selected_slot_size"], str(index).encode()),
            ):
                x = round(center + slot["x"] * distance)
                y = round(center + slot["y"] * distance)
                await input_event(f"move {x} {y} {LOGICAL_SIZE}")
                await expect(reader, reply, f"aim slot {index} at distance {distance}")
            if screenshot and index == 2:
                await asyncio.sleep(0.05)
                async with process("grim", screenshot, env=env) as capture:
                    assert await asyncio.wait_for(capture.wait(), TIMEOUT) == 0
            await input_event("button 1")
            await input_event("button 0")
            await expect(reader, bytes([ord("A") + index]), f"activate slot {index}")
            await expect(reader, b"", f"close slot {index}")


async def check_scaled_layout(runtime, args):
    env = os.environ | {
        "XDG_RUNTIME_DIR": str(runtime), "XDG_CONFIG_HOME": str(runtime / "config"),
        "XDG_CACHE_HOME": str(runtime / "cache"), "XDG_STATE_HOME": str(runtime / "state"),
        "XDG_DATA_HOME": str(runtime / "data"), "WAYLAND_DISPLAY": "wayland-1",
        "XDG_SESSION_TYPE": "wayland", "QT_QPA_PLATFORM": "wayland",
        "QT_QUICK_BACKEND": os.environ.get("QT_QUICK_BACKEND", "software"),
        "HYPRLAND_INSTANCE_SIGNATURE": "fixture",
        "WLR_BACKENDS": "headless", "WLR_HEADLESS_OUTPUTS": "1",
        "WLR_RENDERER": "pixman", "WLR_LIBINPUT_NO_DEVICES": "1",
    }
    hyprland = runtime / "hypr" / "fixture"
    hyprland.mkdir(parents=True)
    config = runtime / "shell"
    config.mkdir()
    (config / "Commons").symlink_to(args.commons)
    (config / "Plugin").symlink_to(HERE.parent)
    (config / "shell.qml").write_text("""import QtQuick
import Quickshell
import "Plugin" as Plugin
ShellRoot {
  id: fixture
  function summon(id, payload) { return overlay.open(payload) }
  function hide(id) { return overlay.close() }
  Plugin.Service { id: bridge; shell: fixture }
  Plugin.Overlay { id: overlay; service: bridge }
}
""")
    sway_config = runtime / "sway.conf"
    physical_size = round(LOGICAL_SIZE * args.scale)
    sway_config.write_text(
        f"xwayland disable\noutput HEADLESS-1 resolution {physical_size}x{physical_size}"
        f" scale {args.scale}\nseat seat0 fallback true\n"
    )
    async def reply(reader, writer):
        await hyprland_request(reader, writer, args.scale)

    pointer_bin = compile_pointer(runtime, args.protocol)
    sway_log = runtime / "sway.log"
    shell_log = runtime / "quickshell.log"
    with sway_log.open("w") as sway_output, shell_log.open("w") as shell_output:
        try:
            async with (
                process("sway", "--unsupported-gpu", "-c", sway_config,
                        env=env, stdout=sway_output, stderr=subprocess.STDOUT) as sway,
                await asyncio.start_unix_server(reply, hyprland / ".socket.sock"),
                await asyncio.start_unix_server(hyprland_events, hyprland / ".socket2.sock"),
            ):
                await wait_for_socket(runtime / "wayland-1", sway)
                async with (
                    process("quickshell", "--no-color", "-p", config / "shell.qml",
                            env=env | {"WAYLAND_DEBUG": "client"},
                            stdout=shell_output, stderr=subprocess.STDOUT) as shell,
                    process(pointer_bin, env=env, stdin=asyncio.subprocess.PIPE,
                            stdout=asyncio.subprocess.PIPE) as pointer,
                ):
                    ring_socket = hyprland / "olog-ring.sock"
                    await wait_for_socket(ring_socket, shell)
                    await check_probe(ring_socket, 3, b"")
                    await check_probe(ring_socket, 2, b"p")
                    await check_slots(pointer, ring_socket, args.screenshot, env)
            trace = shell_log.read_text()
            assert f"logical_size({LOGICAL_SIZE}, {LOGICAL_SIZE})" in trace
            assert f"preferred_scale({round(args.scale * 120)})" in trace
            assert re.search(r"zwlr_layer_surface_v1#\d+\.configure\(\d+, 400, 400\)", trace)
            warnings = [line for line in trace.splitlines() if "WARN scene:" in line]
            assert not warnings, "\n".join(warnings)
        except Exception:
            for log in (sway_log, shell_log):
                print(f"{log.name}\n" + "\n".join(log.read_text().splitlines()[-25:]))
            raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("protocol", type=Path, help="path to wlr-virtual-pointer-unstable-v1.xml")
    parser.add_argument("--commons", type=Path, default=Path("/usr/share/omarchy/shell/Commons"))
    parser.add_argument("--screenshot", type=Path, help="capture the highlighted third slot using grim")
    parser.add_argument("--scale", type=float, choices=[1.25, 2.0], default=1.25)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="olog-layout-", dir="/tmp") as runtime:
        asyncio.run(check_scaled_layout(Path(runtime), args))
    print(f"{args.scale:.0%} Wayland scale, 400×400 logical pixels: all eight slots hover and activate")


if __name__ == "__main__":
    main()
