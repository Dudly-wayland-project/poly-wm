#!/usr/bin/env python3
"""Compare P0 layout.relayout timings in private headless Poly processes.

Build both binaries with the same profile. Each scenario runs in ABBA order;
the result measures elapsed relayout time, not rendering or display latency.
The Wayland helper is shared with tools/ipc-smoke.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import select
import shlex
import shutil
import socket
import statistics
import subprocess
import tempfile
import time


def build_client(root):
    protocols = subprocess.check_output(
        ["pkg-config", "--variable=pkgdatadir", "wayland-protocols"], text=True
    ).strip()
    xml = Path(protocols) / "stable/xdg-shell/xdg-shell.xml"
    for mode, target in [("client-header", "xdg-shell-client-protocol.h"),
                         ("private-code", "xdg-shell-protocol.c")]:
        subprocess.run(["wayland-scanner", mode, str(xml), str(root / target)], check=True)
    flags = shlex.split(subprocess.check_output(
        ["pkg-config", "--cflags", "--libs", "wayland-client"], text=True
    ))
    source = Path(__file__).resolve().parents[1] / "ipc-smoke/client.c"
    subprocess.run(["cc", "-Wall", "-Wextra", "-Werror", "-O2", "-I", str(root),
                    str(source), str(root / "xdg-shell-protocol.c"),
                    "-o", str(root / "client"), *flags], check=True)
    return root / "client"


def run(binary, client_path, root, layout, windows, workspaces, requests, operation):
    root.mkdir()
    runtime = root / "runtime"
    runtime.mkdir(mode=0o700)
    config = root / "config.js"
    config.write_text('''config({xwayland: {enable: false}, general: {
  animations: {enable: false}
}});
layout("scripted", ctx => {
  const result = {};
  for (const window of ctx.windows) result[window.id] = ctx.output.work_area;
  return result;
});
''' + ('''for (const name of ["floating", "floating-partial", "floating-empty"]) {
  layout(name, {kind: "floating", arrange(ctx) {
    const result = {};
    ctx.windows.forEach((window, index) => {
      if (name === "floating" || (name === "floating-partial" && index % 2 === 0)) {
        result[window.id] = window.geometry;
      }
    });
    return result;
  }});
}
''' if layout.startswith("floating") else '') + '''
default_layout(''' + json.dumps(layout) + ''');
''')
    env = dict(os.environ)
    for key in ["POLY_SOCKET", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DISPLAY"]:
        env.pop(key, None)
    env.update(XDG_RUNTIME_DIR=str(runtime), RUST_LOG="error")
    client = None
    with (root / "poly.log").open("w") as log, (root / "client.log").open("w") as client_log:
        poly = subprocess.Popen([str(binary), "--backend", "headless", "--config", str(config)],
                                env=env, stdout=log, stderr=log)
        try:
            deadline = time.monotonic() + 15
            ipc = None
            while time.monotonic() < deadline:
                if poly.poll() is not None:
                    raise RuntimeError(f"Poly exited; see {root}")
                ipc = next(iter(runtime.glob("poly.*.sock")), None)
                if ipc is not None:
                    break
                time.sleep(0.01)
            if ipc is None:
                raise RuntimeError(f"IPC startup timed out; see {root}")
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
                sock.settimeout(10)
                sock.connect(str(ipc))
                with sock.makefile("rb") as reader:
                    def request(value):
                        sock.sendall((json.dumps(value) + "\n").encode())
                        line = reader.readline()
                        if not line:
                            raise RuntimeError(f"IPC disconnected; see {root}")
                        reply = json.loads(line)
                        if "Ok" not in reply:
                            raise RuntimeError(f"IPC request failed: {reply}")
                        return reply["Ok"]

                    display = next(path.name for path in runtime.glob("wayland-*")
                                   if not path.name.endswith(".lock"))
                    client = subprocess.Popen([str(client_path), str(windows)],
                                              env=dict(env, WAYLAND_DISPLAY=display),
                                              stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                              stderr=client_log, text=True)
                    if not select.select([client.stdout], [], [], 15)[0]:
                        raise RuntimeError(f"Wayland helper timed out; see {root}")
                    if client.stdout.readline().strip() != "ready":
                        raise RuntimeError(f"Wayland helper failed; see {root}")
                    live = request("Windows")["Windows"]
                    assert len(live) == windows, len(live)
                    for index, window in enumerate(sorted(live, key=lambda w: w["id"])):
                        request({"Action": {"FocusWindow": {"id": window["id"]}}})
                        request({"Action": {"MoveWindowToWorkspace": {"index": index % workspaces + 1}}})
                    # Moving can release transactions and schedule a redraw;
                    # warm the exact repeated request before taking a delta.
                    command = ({"LayoutSwitch": {"output": "headless", "name": layout}}
                               if operation == "layout-switch" else {"Action": "MoveWindowRight"})
                    for _ in range(128):
                        request(command)
                    live = request("Windows")["Windows"]
                    assert len(live) == windows
                    assert len({w["workspace"] for w in live}) == workspaces
                    assert all(w["layout"] == layout for w in request("Workspaces")["Workspaces"])
                    if layout.startswith("floating"):
                        assert all(w["is_floating"] and w["is_layout_managed"] for w in live)
                        assert all(w["layout_kind"] == "floating" for w in request("Workspaces")["Workspaces"])
                    before = request("Metrics")["Metrics"]
                    for _ in range(requests):
                        request(command)
                    after = request("Metrics")["Metrics"]
                    first = before["layout"]["relayout"]
                    last = after["layout"]["relayout"]
                    samples = last["samples"] - first["samples"]
                    total_ns = last["total_ns"] - first["total_ns"]
                    assert samples == requests, (samples, requests)
                    final_windows = request("Windows")["Windows"]
                    assert {w["id"]: w for w in final_windows} == {w["id"]: w for w in live}
                    assert all(w["layout"] == layout for w in request("Workspaces")["Workspaces"])
                    result = {"binary": str(binary), "layout": layout, "windows": windows,
                              "workspaces": workspaces, "requests": requests, "samples": samples,
                              "operation": operation,
                              "relayout_total_ns": total_ns, "relayout_ns_per_call": total_ns / samples,
                              "before": before, "after": after}
                    (root / "results.json").write_text(json.dumps(result, indent=2) + "\n")
                    request({"Action": "Quit"})
                    assert poly.wait(timeout=5) == 0
                    return result
        finally:
            if client is not None:
                if client.stdin is not None:
                    client.stdin.close()
                try:
                    client.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    client.kill()
                    client.wait(timeout=5)
            if poly.poll() is None:
                poly.terminate()
                try:
                    poly.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    poly.kill()
                    poly.wait(timeout=5)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, help="omit for standalone candidate measurements")
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--windows", type=int, choices=range(2, 129), default=32, metavar="2..128")
    parser.add_argument("--workspaces", type=int, default=1)
    parser.add_argument("--requests", type=int, default=2000)
    parser.add_argument("--operation", choices=["layout-switch", "move-window"], default="layout-switch")
    parser.add_argument("--rounds", type=int, default=1, help="number of ABBA rounds per layout")
    parser.add_argument("--layouts", nargs="+", default=["columns", "scripted"],
                        choices=["columns", "scripted", "floating", "floating-partial", "floating-empty"])
    parser.add_argument("--artifacts-dir", type=Path)
    args = parser.parse_args()
    if args.requests < 1 or args.rounds < 1 or not 1 <= args.workspaces <= args.windows:
        parser.error("positive requests/rounds and 1 <= workspaces <= windows are required")
    if args.operation == "move-window" and args.windows < args.workspaces * 2:
        parser.error("move-window needs at least two windows per workspace")
    for command in ["cc", "pkg-config", "wayland-scanner"]:
        if shutil.which(command) is None:
            parser.error(f"{command} is required")
    binaries = {name: getattr(args, name).resolve() for name in ["baseline", "candidate"]
                if getattr(args, name) is not None}
    for binary in binaries.values():
        if not binary.is_file() or not os.access(binary, os.X_OK):
            parser.error(f"{binary} is not an executable file")
    base = args.artifacts_dir
    if base is None and Path("/tmp/opencode").is_dir():
        base = Path("/tmp/opencode")
    root = Path(tempfile.mkdtemp(prefix="poly-layout-bench-", dir=base)).resolve()
    print(f"Artifacts: {root}", flush=True)
    client = build_client(root)
    results = []
    for layout in args.layouts:
        for round_index in range(args.rounds):
            order = ["baseline", "candidate", "candidate", "baseline"] if args.baseline else ["candidate"]
            for step, name in enumerate(order):
                target = root / f"{layout}-{round_index}-{step}-{name}"
                result = run(binaries[name], client, target, layout, args.windows,
                             args.workspaces, args.requests, args.operation)
                results.append({"name": name, **result})
                print(f"{layout} {name}: {result['relayout_ns_per_call'] / 1000:.2f} us/call", flush=True)
    summary = {}
    for layout in args.layouts:
        costs = {name: statistics.mean(r["relayout_ns_per_call"] for r in results
                                      if r["name"] == name and r["layout"] == layout)
                 for name in binaries}
        summary[layout] = dict(costs)
        if args.baseline:
            summary[layout]["reduction_percent"] = 100 * (1 - costs["candidate"] / costs["baseline"])
    hashes = {name: hashlib.sha256(binary.read_bytes()).hexdigest() for name, binary in binaries.items()}
    environment = {"platform": platform.platform(), "python": platform.python_version(),
                   "cpu_affinity": sorted(os.sched_getaffinity(0))}
    (root / "results.json").write_text(json.dumps({"sha256": hashes, "environment": environment,
                                                   "runs": results, "summary": summary}, indent=2) + "\n")
    print(json.dumps(summary, indent=2), flush=True)


if __name__ == "__main__":
    main()
