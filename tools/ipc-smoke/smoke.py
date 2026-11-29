#!/usr/bin/env python3
"""Check event-stream replicas against live queries in a private headless Poly.

Requires a workspace build, Python 3, a C compiler, pkg-config, wayland-scanner,
and the wayland-client/wayland-protocols development files. No display is used.
The helper changes real xdg-shell metadata; all processes belong to this test.
"""

import argparse
import copy
import json
import os
from pathlib import Path
import select
import shlex
import shutil
import socket
import subprocess
import tempfile
import time


class Stream:
    def __init__(self, path, prefix=()):
        self.socket = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.socket.settimeout(5)
        self.socket.connect(str(path))
        self.buffer = b""
        self.state = {"workspaces": [], "windows": {}, "outputs": {}}
        values = [*prefix, "EventStream"]
        self.socket.sendall(b"".join((json.dumps(value) + "\n").encode() for value in values))
        for _ in values:
            assert self.line() == {"Ok": "Handled"}
        for name in ["WorkspacesChanged", "WindowsChanged", "OutputsChanged", "ConfigLoaded"]:
            event = self.line()
            assert list(event) == [name], event
            self.apply(event)
        self.socket.setblocking(False)

    def line(self):
        while b"\n" not in self.buffer:
            data = self.socket.recv(65536)
            if not data:
                raise RuntimeError("event stream disconnected")
            self.buffer += data
        line, self.buffer = self.buffer.split(b"\n", 1)
        return json.loads(line)

    def apply(self, event):
        name, value = next(iter(event.items()))
        if name == "WorkspacesChanged":
            self.state["workspaces"] = value["workspaces"]
        elif name == "WindowsChanged":
            self.state["windows"] = {window["id"]: window for window in value["windows"]}
        elif name == "OutputsChanged":
            self.state["outputs"] = {output["name"]: output for output in value["outputs"]}
        elif name == "WindowOpenedOrChanged":
            self.state["windows"][value["window"]["id"]] = value["window"]
        elif name == "WindowClosed":
            self.state["windows"].pop(value["id"], None)
        elif name == "WindowFocusChanged":
            for window in self.state["windows"].values():
                window["is_focused"] = window["id"] == value["id"]
        elif name in ["FloatingChanged", "FullscreenChanged"]:
            window = self.state["windows"].get(value["id"])
            if window is not None:
                field = "is_floating" if name == "FloatingChanged" else "fullscreen"
                window[field] = value["floating" if name == "FloatingChanged" else "fullscreen"]
        elif name in ["WorkspaceActiveWindowChanged", "LayoutChanged"]:
            for workspace in self.state["workspaces"]:
                index = value.get("index", value.get("workspace_index"))
                if workspace["output"] == value["output"] and workspace["index"] == index:
                    field = "active_window_id" if name == "WorkspaceActiveWindowChanged" else "layout"
                    workspace[field] = value["active_window_id" if name == "WorkspaceActiveWindowChanged" else "name"]
                    if name == "LayoutChanged":
                        workspace["layout_kind"] = value.get("kind", "tiling")
        elif name in ["OutputAdded", "OutputChanged"]:
            self.state["outputs"][value["output"]["name"]] = value["output"]
        elif name == "OutputRemoved":
            self.state["outputs"].pop(value["name"], None)
        elif name != "ConfigLoaded":
            raise RuntimeError(f"unexpected event: {event}")

    def drain(self):
        events = []
        while True:
            if b"\n" in self.buffer:
                event = self.line()
                self.apply(event)
                events.append(event)
                continue
            try:
                data = self.socket.recv(65536)
            except BlockingIOError:
                return events
            if not data:
                raise RuntimeError("event stream disconnected")
            self.buffer += data


def main():
    here = Path(__file__).resolve().parent
    repo = here.parents[1]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--poly", type=Path, default=repo / "target/debug/poly")
    parser.add_argument("--windows", type=int, default=2, choices=range(2, 33), metavar="2..32")
    parser.add_argument("--cost-only", action="store_true", help="measure unchanged subscribed refreshes using P0 Metrics")
    parser.add_argument("--cost-layout", choices=["columns", "floating"], default="columns",
                        help="layout used by --cost-only (default: columns)")
    parser.add_argument("--requests", type=int, default=2000, help="Version requests in --cost-only mode (default: 2000)")
    parser.add_argument("--artifacts-dir", type=Path)
    args = parser.parse_args()
    if args.requests < 1:
        parser.error("--requests must be positive")
    for command in ["cc", "pkg-config", "wayland-scanner"]:
        if shutil.which(command) is None:
            parser.error(f"{command} is required")
    if not args.poly.is_file():
        parser.error(f"{args.poly} is missing; run cargo build --workspace")
    base = args.artifacts_dir
    if base is None and Path("/tmp/opencode").is_dir():
        base = Path("/tmp/opencode")
    root = Path(tempfile.mkdtemp(prefix="poly-ipc-smoke-", dir=base))
    runtime = root / "runtime"
    runtime.mkdir(mode=0o700)
    protocols = subprocess.check_output(["pkg-config", "--variable=pkgdatadir", "wayland-protocols"], text=True).strip()
    xml = Path(protocols) / "stable/xdg-shell/xdg-shell.xml"
    for mode, target in [("client-header", "xdg-shell-client-protocol.h"), ("private-code", "xdg-shell-protocol.c")]:
        subprocess.run(["wayland-scanner", mode, str(xml), str(root / target)], check=True)
    flags = shlex.split(subprocess.check_output(["pkg-config", "--cflags", "--libs", "wayland-client"], text=True))
    subprocess.run(["cc", "-Wall", "-Wextra", "-Werror", "-O2", "-I", str(root),
                    str(here / "client.c"), str(root / "xdg-shell-protocol.c"),
                    "-o", str(root / "client"), *flags], check=True)
    config = root / "config.js"
    config.write_text('''config({xwayland: {enable: false}, general: {
  animations: {duration: 0, window_close: {duration: 0}}
}});
layout("ipc-smoke", ctx => {
  const result = {};
  for (const window of ctx.windows) result[window.id] = ctx.output.work_area;
  return result;
});
layout("free-smoke", {kind: "floating", arrange: ctx => ({})});
output("headless", {scale: 1, position: {x: 0, y: 0}});
''')
    if args.cost_only and args.cost_layout == "floating":
        with config.open("a") as file:
            file.write('default_layout("free-smoke");\n')
    env = dict(os.environ)
    for key in ["POLY_SOCKET", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DISPLAY"]:
        env.pop(key, None)
    env.update(XDG_RUNTIME_DIR=str(runtime),
               RUST_LOG="warn" if args.cost_only else "warn,poly::core::ipc::events=trace")
    streams = []
    client = None
    results = {}
    with (root / "poly.log").open("w") as log, (root / "client.log").open("w") as client_log:
        poly = subprocess.Popen([str(args.poly.resolve()), "--backend", "headless", "--config", str(config)],
                                env=env, stdout=log, stderr=log)
        try:
            deadline = time.monotonic() + 10
            ipc = None
            while time.monotonic() < deadline:
                if poly.poll() is not None:
                    raise RuntimeError(f"Poly exited ({poly.returncode}); see {root}")
                ipc = next(iter(runtime.glob("poly.*.sock")), None)
                if ipc:
                    break
                time.sleep(0.01)
            if ipc is None:
                raise RuntimeError(f"IPC startup timed out; see {root}")

            def request(value):
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
                    sock.settimeout(5)
                    sock.connect(str(ipc))
                    sock.sendall((json.dumps(value) + "\n").encode())
                    with sock.makefile("rb") as reader:
                        reply = json.loads(reader.readline())
                    if "Ok" not in reply:
                        raise RuntimeError(f"IPC request failed: {reply}")
                    return reply["Ok"]

            def check(label):
                deadline = time.monotonic() + 5
                collected = [[] for _ in streams]
                while True:
                    live = {"workspaces": request("Workspaces")["Workspaces"],
                            "windows": {window["id"]: window for window in request("Windows")["Windows"]},
                            "outputs": request("Outputs")["Outputs"]}
                    for stream, events in zip(streams, collected):
                        events.extend(stream.drain())
                    if all(stream.state == live and list(stream.state["windows"]) == list(live["windows"])
                           for stream in streams):
                        results[label] = {"events": collected, "state": copy.deepcopy(live)}
                        print(f"PASS {label}", flush=True)
                        return live
                    if time.monotonic() > deadline:
                        (root / "failure.json").write_text(json.dumps({
                            "label": label, "live": live, "replicas": [stream.state for stream in streams],
                            "events": collected,
                        }, indent=2))
                        raise RuntimeError(f"{label}: event replicas differ from live queries; see {root}")
                    time.sleep(0.01)

            def client_line(expected):
                if not select.select([client.stdout], [], [], 10)[0]:
                    raise RuntimeError(f"Wayland helper timed out; see {root}")
                line = client.stdout.readline().strip()
                if line != expected:
                    raise RuntimeError(f"Wayland helper returned {line!r}; see {root}")

            def command(value):
                client.stdin.write(value + "\n")
                client.stdin.flush()
                client_line("done")

            def unchanged(label):
                before = request("Metrics")["Metrics"]
                offset = (root / "poly.log").stat().st_size
                for _ in range(256):
                    request("Version")
                for _ in range(64):
                    command("1 commit")
                check(label)
                after = request("Metrics")["Metrics"]
                trace = (root / "poly.log").read_bytes()[offset:].decode()
                rebuilds = trace.count("refreshing IPC snapshots")
                assert rebuilds == 0, f"{label}: unchanged state rebuilt {rebuilds} snapshots"
                results[label + "-cost"] = {"snapshot_batches": rebuilds, "before": before, "after": after}

            streams.append(Stream(ipc))
            check("initial-snapshot")
            display = next(path.name for path in runtime.glob("wayland-*") if not path.name.endswith(".lock"))
            client = subprocess.Popen([str(root / "client"), str(args.windows)],
                                      env=dict(env, WAYLAND_DISPLAY=display), text=True,
                                      stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=client_log)
            client_line("ready")
            live = check("mapped-windows")
            assert len(live["windows"]) == args.windows
            if args.cost_only:
                # One persistent query connection makes every request wake a
                # subscribed event loop without rebuilding data for the query.
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
                    sock.settimeout(5)
                    sock.connect(str(ipc))
                    with sock.makefile("rb") as reader:
                        def version():
                            sock.sendall(b'"Version"\n')
                            assert "Version" in json.loads(reader.readline())["Ok"]

                        for _ in range(128):
                            version()
                        check("cost-warmup")
                        before = request("Metrics")["Metrics"]
                        for _ in range(args.requests):
                            version()
                        after = request("Metrics")["Metrics"]
                assert not streams[0].drain(), "state changed during unchanged-refresh measurement"
                first_phase, last_phase = before["loop_time"]["ipc"], after["loop_time"]["ipc"]
                samples = last_phase["samples"] - first_phase["samples"]
                total_ns = last_phase["total_ns"] - first_phase["total_ns"]
                assert samples > 0
                cost = {"binary": str(args.poly.resolve()), "windows": args.windows,
                        "layout": args.cost_layout,
                        "subscribers": len(streams), "requests": args.requests, "samples": samples,
                        "ipc_total_ns": total_ns, "ipc_ns_per_refresh": total_ns / samples}
                results["cost"] = {**cost, "before": before, "after": after}
                (root / "results.json").write_text(json.dumps(results, indent=2))
                print(json.dumps(cost), flush=True)
                request({"Action": "Quit"})
                assert poly.wait(timeout=5) == 0
                return
            first = next(window["id"] for window in live["windows"].values() if window["title"] == "ipc-smoke-0")
            command("0 title changed title — IPC")
            assert check("title")["windows"][first]["title"] == "changed title — IPC"
            command("0 app-id org.poly.changed")
            assert check("app-id")["windows"][first]["app_id"] == "org.poly.changed"
            request({"Action": {"MinimizeWindow": {"id": first}}})
            assert check("minimized")["windows"][first]["is_minimized"]
            command("0 title changed while minimized")
            assert check("minimized-title")["windows"][first]["title"] == "changed while minimized"
            request({"Action": {"RestoreWindow": {"id": first}}})
            assert not check("restored")["windows"][first]["is_minimized"]
            for action, field, expected in [("ToggleFloating", "is_floating", True),
                                            ("ToggleFullscreen", "fullscreen", "Fullscreen"),
                                            ("ToggleFullscreen", "fullscreen", None)]:
                request({"Action": action})
                assert check(f"{action}-{expected}")["windows"][first][field] == expected
            command("0 fullscreen")
            assert check("client-fullscreen")["windows"][first]["fullscreen"] == "Fullscreen"
            command("0 unfullscreen")
            assert check("client-unfullscreen")["windows"][first]["fullscreen"] is None
            command("0 minimize")
            assert check("client-minimize")["windows"][first]["is_minimized"]
            request({"Action": {"RestoreWindow": {"id": first}}})
            assert not check("client-restored")["windows"][first]["is_minimized"]
            request({"Action": {"MoveWindowToWorkspace": {"index": 3}}})
            assert check("moved-workspace")["windows"][first]["workspace"] == 3
            # Both requests are read in one callback. The first subscriber must
            # see the action even though the second immediately asks to stream.
            streams.append(Stream(ipc, prefix=[{"Action": {"FocusWorkspace": {"index": 2}}}]))
            check("same-batch-subscription")
            request({"LayoutSwitch": {"output": "headless", "name": "ipc-smoke"}})
            live = check("scripted-layout")
            assert next(workspace for workspace in live["workspaces"] if workspace["is_focused"])["layout"] == "ipc-smoke"
            assert all(any("LayoutChanged" in event for event in events)
                       for events in results["scripted-layout"]["events"])
            request({"Action": {"FocusWindow": {"id": first}}})
            request({"Action": {"MoveWindowToWorkspace": {"index": 2}}})
            request({"Action": "ToggleFloating"})
            assert check("reattached-to-layout")["windows"][first]["is_layout_managed"]
            request({"LayoutSwitch": {"output": "headless", "name": "free-smoke"}})
            live = check("floating-layout")
            assert live["windows"][first]["is_floating"]
            assert live["windows"][first]["is_layout_managed"]
            assert next(w for w in live["workspaces"] if w["is_focused"])["layout_kind"] == "floating"
            for managed in [False, True]:
                request({"Action": "ToggleFloating"})
                label = f"free-layout-managed-{managed}"
                window = check(label)["windows"][first]
                assert window["is_floating"] and window["is_layout_managed"] == managed
                assert all(any("WindowOpenedOrChanged" in event for event in events)
                           for events in results[label]["events"])
                assert all(not any("FloatingChanged" in event for event in events)
                           for events in results[label]["events"])
            request({"Action": {"MinimizeWindow": {"id": first}}})
            check("free-layout-minimized")
            original = config.read_text()
            for kind in ["tiling", "floating"]:
                config.write_text(original.replace('kind: "floating"', f'kind: "{kind}"'))
                request("ReloadConfig")
                label = f"reload-same-layout-{kind}"
                live = check(label)
                window = live["windows"][first]
                assert window["is_minimized"] and window["is_layout_managed"]
                assert window["is_floating"] == (kind == "floating")
                assert all(any(event.get("LayoutChanged", {}).get("kind") == kind for event in events)
                           for events in results[label]["events"])
            request({"Action": {"RestoreWindow": {"id": first}}})
            check("free-layout-restored")
            streams.append(Stream(ipc))
            check("floating-layout-new-subscriber")
            unchanged("unchanged-floating-dispatches")
            request({"LayoutSwitch": {"output": "headless", "name": "columns"}})
            check("builtin-layout")
            request({"OutputConfig": {"output": "headless", "action": {"Scale": 1.5}}})
            assert check("output-scale")["outputs"]["headless"]["scale"] == 1.5
            request({"OutputConfig": {"output": "headless", "action": {"Position": {"x": 80, "y": 40}}}})
            assert check("output-position")["outputs"]["headless"]["position"] == [80, 40]
            request("ReloadConfig")
            output = check("reload")["outputs"]["headless"]
            assert output["scale"] == 1 and output["position"] == [0, 0]
            command("0 unmap")
            assert first not in check("unmapped")["windows"]
            command("0 map")
            live = check("remapped")
            assert len(live["windows"]) == args.windows
            assert first not in live["windows"]

            unchanged("unchanged-dispatches")
            for stream in streams:
                stream.socket.close()
            streams.clear()
            request({"Action": {"FocusWorkspace": {"index": 5}}})
            streams.append(Stream(ipc))
            live = check("resubscription")
            assert next(workspace for workspace in live["workspaces"] if workspace["is_focused"])["index"] == 5
            client.stdin.close()
            assert client.wait(timeout=5) == 0
            assert not check("destroyed-windows")["windows"]
            (root / "results.json").write_text(json.dumps(results, indent=2))
            request({"Action": "Quit"})
            assert poly.wait(timeout=5) == 0
            print("All IPC replicas matched live queries; unchanged dispatches rebuilt no snapshots.", flush=True)
        finally:
            for stream in streams:
                stream.socket.close()
            for proc in [client, poly]:
                if proc is not None and proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait(timeout=5)
            print(f"Artifacts: {root}", flush=True)


if __name__ == "__main__":
    main()
