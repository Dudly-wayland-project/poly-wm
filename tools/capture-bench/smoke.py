#!/usr/bin/env python3
"""Verify SHM capture in an isolated Weston/Poly nested session.

Requires Python 3, Weston, weston-simple-shm and `cargo build --workspace`.
Pixel verification adds CPU work; these are correctness tests, not benchmarks.
All subprocesses and sockets belong to this test, and logs are retained.
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import tempfile
import time


def main():
    repo = Path(__file__).resolve().parents[2]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--poly", type=Path, default=repo / "target/debug/poly")
    parser.add_argument("--bench", type=Path, default=repo / "target/debug/poly-capture-bench")
    parser.add_argument("--weston-renderer", choices=["gl", "pixman"], default="gl")
    parser.add_argument("--artifacts-dir", type=Path)
    args = parser.parse_args()
    for command in ["weston", "weston-simple-shm"]:
        if shutil.which(command) is None:
            parser.error(f"{command} is required")
    for binary in [args.poly, args.bench]:
        if not binary.is_file():
            parser.error(f"{binary} is missing; run cargo build --workspace")

    base = args.artifacts_dir
    if base is None and Path("/tmp/opencode").is_dir():
        base = Path("/tmp/opencode")
    root = Path(tempfile.mkdtemp(prefix="poly-capture-smoke-", dir=base))
    runtime = root / "runtime"
    runtime.mkdir(mode=0o700)
    config = root / "config.js"
    config.write_text('''config({xwayland: {enable: false}, general: {
  animations: {duration: 0, window_close: {duration: 0}},
  border: {width: 0, radius: 0}
}});
window_rule({match: {app_id: "*"}, float: true});
output("*", {background: "#2468ac"});
''')
    env = dict(os.environ)
    for key in ["POLY_SOCKET", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DISPLAY"]:
        env.pop(key, None)
    env.update(
        XDG_RUNTIME_DIR=str(runtime),
        RUST_LOG="poly=debug,smithay=info,warn",
        WINIT_UNIX_BACKEND="wayland",
    )
    processes = []
    logs = []

    def start(name, command, child_env):
        log = (root / f"{name}.log").open("w")
        logs.append(log)
        proc = subprocess.Popen(command, env=child_env, stdout=log, stderr=log)
        processes.append(proc)
        return proc

    def wait_for(predicate, proc):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                raise RuntimeError(f"process exited ({proc.returncode}); see {root}")
            value = predicate()
            if value:
                return value
            time.sleep(0.02)
        raise RuntimeError(f"startup timed out; see {root}")

    try:
        weston = start("weston", [
            "weston", "--backend=headless", f"--renderer={args.weston_renderer}",
            "--fake-seat", "--shell=kiosk-shell.so", "--no-config", "--idle-time=0",
            "--width=1280", "--height=800", "--socket=weston-capture-test",
        ], env)
        wait_for(lambda: (runtime / "weston-capture-test").exists(), weston)
        poly = start("poly", [str(args.poly.resolve()), "--backend", "winit", "--config", str(config)],
                     dict(env, WAYLAND_DISPLAY="weston-capture-test"))
        ipc = wait_for(lambda: next(iter(runtime.glob("poly.*.sock")), None), poly)

        def request(value):
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
                sock.settimeout(10)
                sock.connect(str(ipc))
                sock.sendall((json.dumps(value) + "\n").encode())
                with sock.makefile("rb") as reader:
                    reply = json.loads(reader.readline())
                if "Ok" not in reply:
                    raise RuntimeError(f"IPC request failed: {reply}")
                return reply["Ok"]

        wait_for(lambda: request("Outputs").get("Outputs"), poly)
        display = next(path.name for path in runtime.glob("wayland-*") if not path.name.endswith(".lock"))
        client_env = dict(env, WAYLAND_DISPLAY=display, POLY_SOCKET=str(ipc))
        results = {}

        def run_case(name, buffers, frames=24, extra=(), idle=False):
            before = request("Metrics")["Metrics"]
            ppm = root / f"{name}.ppm"
            result = subprocess.run([
                str(args.bench.resolve()), "--verify", "--frames", str(frames),
                "--buffers", str(buffers), "--ppm", str(ppm), *extra,
            ], env=client_env, text=True, capture_output=True, timeout=45)
            (root / f"{name}.log").write_text(result.stdout + result.stderr)
            if result.returncode != 0:
                raise RuntimeError(f"{name} failed:\n{result.stdout}{result.stderr}")
            if "verified: every completed buffer" not in result.stdout:
                raise RuntimeError(f"{name} did not verify its pixels")
            # The corner is outside the floating test surface. Verify the known
            # scene too, so an uninitialized but self-consistent image fails.
            image = ppm.read_bytes().split(b"\n", 3)[3]
            if image[:3] != bytes.fromhex("2468ac"):
                raise RuntimeError(f"{name}: incorrect background {image[:3].hex()}")
            after = request("Metrics")["Metrics"]
            delta = {key: after["capture"][key] - before["capture"][key]
                     for key in ["frames", "unchanged", "deferred", "failed", "readback_completed", "readback_failed", "bytes_read_back"]}
            if delta["failed"] or delta["readback_failed"]:
                raise RuntimeError(f"{name}: capture failed: {delta}")
            if idle and delta["unchanged"] != frames - buffers:
                raise RuntimeError(f"{name}: idle buffers were unnecessarily copied: {delta}")
            if "--damage-whole" in extra and delta["unchanged"]:
                raise RuntimeError(f"{name}: client damage was ignored: {delta}")
            results[name] = {"delta": delta, "metrics": after}
            print(f"PASS {name}: {json.dumps(delta)}", flush=True)

        run_case("idle-single", 1, idle=True)
        run_case("idle-rotation", 3, idle=True)
        run_case("client-overwrite", 3, extra=["--damage-whole"])
        run_case("evicted-buffers", 13, frames=39)
        run_case("cancel-and-retry", 3, extra=["--abort-first"])
        client = start("simple-shm", ["weston-simple-shm"], client_env)
        wait_for(lambda: request("Windows").get("Windows"), poly)
        # Drain mapping/configure changes before exercising incremental damage.
        time.sleep(0.3)
        for buffers in [1, 3, 13]:
            run_case(f"animated-{buffers}-buffers", buffers, frames=60, extra=["--interval-ms", "8"])
        client.terminate()
        client.wait(timeout=5)
        wait_for(lambda: not request("Windows").get("Windows"), poly)
        run_case("idle-after-animation", 3, idle=True)
        (root / "results.json").write_text(json.dumps(results, indent=2))
        request({"Action": "Quit"})
        poly.wait(timeout=5)
        if poly.returncode != 0:
            raise RuntimeError(f"Poly exited with status {poly.returncode}")
        print("All capture cases passed. These results do not measure native DRM presentation.", flush=True)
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
        print(f"Artifacts: {root}", flush=True)


if __name__ == "__main__":
    main()
