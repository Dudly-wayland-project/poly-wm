#!/usr/bin/env python3
"""Compare Kitty-style single-pixel startup buffers with normal window buffers.

Runs Poly nested in a private software-rendered Weston and captures real pixels.
Requires a workspace build, Weston with the headless backend, a C compiler,
pkg-config, wayland-scanner and the Wayland development packages.
"""

import argparse
import json
import os
from pathlib import Path
import select
import shlex
import socket
import subprocess
import tempfile
import time


def main():
    here = Path(__file__).resolve().parent
    repo = here.parents[1]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--poly", type=Path, default=repo / "target/debug/poly")
    args = parser.parse_args()
    root = Path(tempfile.mkdtemp(prefix="poly-window-", dir="/tmp/opencode"))
    print(f"Artifacts: {root}", flush=True)
    runtime = root / "run"
    runtime.mkdir(mode=0o700)
    protocols = Path(subprocess.check_output(
        ["pkg-config", "--variable=pkgdatadir", "wayland-protocols"], text=True).strip())
    sources = []
    for name, relative in [
        ("xdg-shell", "stable/xdg-shell/xdg-shell.xml"),
        ("xdg-decoration", "unstable/xdg-decoration/xdg-decoration-unstable-v1.xml"),
        ("viewporter", "stable/viewporter/viewporter.xml"),
        ("single-pixel-buffer", "staging/single-pixel-buffer/single-pixel-buffer-v1.xml"),
    ]:
        for mode, suffix in [("client-header", "client-protocol.h"), ("private-code", "protocol.c")]:
            output = root / f"{name}-{suffix}"
            subprocess.run(["wayland-scanner", mode, str(protocols / relative), str(output)], check=True)
            if suffix.endswith(".c"):
                sources.append(str(output))
    flags = shlex.split(subprocess.check_output(
        ["pkg-config", "--cflags", "--libs", "wayland-client"], text=True))
    subprocess.run(["cc", "-Wall", "-Wextra", "-Werror", "-O2", "-I", str(root),
                    str(here / "client.c"), *sources, "-o", str(root / "client"), *flags], check=True)
    config = root / "config.js"
    config.write_text('''config({xwayland: {enable: false}, general: {
  animations: {duration: 0, window_open: {duration: 0}, window_close: {duration: 0}},
  border: {width: 3, radius: 28}, shadow: {enable: false}, blur: {enable: false}
}});
window_rule({float: true});
output("*", {background: "#000000"});
''')
    env = dict(os.environ)
    for key in ["POLY_SOCKET", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DISPLAY"]:
        env.pop(key, None)
    env.update(XDG_RUNTIME_DIR=str(runtime), RUST_LOG="poly=debug,smithay=warn,warn",
               WINIT_UNIX_BACKEND="wayland", LIBGL_ALWAYS_SOFTWARE="1")
    processes, logs = [], []

    def start(name, command, child_env, interactive=False):
        log = (root / f"{name}.log").open("w")
        logs.append(log)
        proc = subprocess.Popen(command, env=child_env, stderr=log,
                                stdout=subprocess.PIPE if interactive else log,
                                stdin=subprocess.PIPE if interactive else subprocess.DEVNULL,
                                text=True)
        processes.append(proc)
        return proc

    def wait_for(predicate, proc):
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                raise RuntimeError(f"Process exited ({proc.returncode}); see {root}")
            value = predicate()
            if value:
                return value
            time.sleep(0.01)
        raise RuntimeError(f"Startup timed out; see {root}")

    try:
        weston = start("weston", ["weston", "--backend=headless", "--renderer=pixman", "--fake-seat",
                        "--shell=kiosk-shell.so", "--no-config", "--idle-time=0", "--width=1280",
                        "--height=800", "--socket=weston-window"], env)
        wait_for(lambda: (runtime / "weston-window").exists(), weston)
        poly = start("poly", [str(args.poly.resolve()), "--backend", "winit", "--config", str(config)],
                     dict(env, WAYLAND_DISPLAY="weston-window"))
        ipc = wait_for(lambda: next(iter(runtime.glob("poly.*.sock")), None), poly)

        def request(value):
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
                sock.settimeout(10)
                sock.connect(str(ipc))
                sock.sendall((json.dumps(value) + "\n").encode())
                with sock.makefile("rb") as reader:
                    reply = json.loads(reader.readline())
                assert "Ok" in reply, reply
                return reply["Ok"]

        wait_for(lambda: request("Outputs")["Outputs"], poly)
        display = next(path.name for path in runtime.glob("wayland-*") if not path.name.endswith(".lock"))
        client_env = dict(env, WAYLAND_DISPLAY=display, POLY_SOCKET=str(ipc))
        client = start("client", [str(root / "client")], client_env, interactive=True)

        def line(label):
            assert select.select([client.stdout], [], [], 10)[0], "client response timed out"
            reply = client.stdout.readline().strip()
            assert reply.startswith(label + " "), reply
            return [int(value) for value in reply.split()[1:]]

        def command(value):
            client.stdin.write(value + "\n")
            client.stdin.flush()
            return line("done")

        ready = line("ready")
        wait_for(lambda: request("Windows")["Windows"], poly)

        def capture(name):
            output = root / f"{name}.ppm"
            result = subprocess.run([str(repo / "target/debug/poly-capture-bench"), "--frames", "1",
                                     "--buffers", "1", "--ppm", str(output), "--verify"],
                                    env=client_env, text=True, capture_output=True, timeout=20)
            (root / f"{name}.log").write_text(result.stdout + result.stderr)
            assert result.returncode == 0, result.stderr
            return output.read_bytes().split(b"\n", 3)[3]

        results = {"initial_size": ready, "rendering": {}}
        original = config.read_text()
        shader = root / "window.frag"
        shader.write_text("vec4 window_shade(vec2 uv, vec4 color) {\n"
                          "return vec4(color.rgb * vec3(0.5, 1.0, 0.5), color.a);\n}\n")
        for name, extra in [
            ("rounded", ""),
            ("opacity", 'config({general: {opacity: 0.6}});'),
            ("custom-shader", f'config({{general: {{window_shader: {json.dumps(str(shader))}}}}});'),
            ("fractional-scale", 'output("*", {scale: 1.5});'),
        ]:
            if extra:
                config.write_text(original + extra + "\n")
                request({"Action": "ReloadConfig"})
            command("solid")
            solid = capture(f"{name}-solid")
            command("shm")
            texture = capture(f"{name}-shm")
            assert len(solid) == len(texture) and len(solid) > 0
            delta = max(abs(a - b) for a, b in zip(solid, texture))
            differences = sum(solid[i:i + 3] != texture[i:i + 3] for i in range(0, len(solid), 3))
            results["rendering"][name] = {"differing_pixels": differences, "max_channel_delta": delta}
            (root / "results.json").write_text(json.dumps(results, indent=2) + "\n")
            # Float colors and sampled UNORM8 colors can differ by one level.
            # Fractional scaling also rounds a 1x1 source differently from a
            # full-size texture at a few antialiased edge pixels. The original
            # square-corner bug has a maximum channel delta of 153.
            tolerance = 16 if name == "fractional-scale" else 1
            assert delta <= tolerance, f"{name}: single-pixel and shm frames differ by {delta}; see {root}"
            assert sum(value > 20 for value in solid) > 1000, "Captured window is empty"
            command("solid")
            assert capture(f"{name}-solid-again") == solid, "Single-pixel frame is not stable"
            print(f"PASS {name}: single-pixel vs shm maximum channel delta {delta}", flush=True)
        request({"Action": "Quit"})
        poly.wait(timeout=5)
    finally:
        for proc in reversed(processes):
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)
        for log in logs:
            log.close()


if __name__ == "__main__":
    main()
