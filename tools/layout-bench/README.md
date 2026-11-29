# Layout cost comparison

Build and save a baseline binary before making changes, then build the candidate
with the same release profile. Run from the repository root:

```sh
python3 tools/layout-bench/bench.py \
  --baseline /path/to/baseline/poly --candidate target/release/poly \
  --windows 32 --workspaces 1 --requests 2000 --rounds 2
```

The runner requires Python 3, a C compiler, `pkg-config`, `wayland-scanner`, and
the Wayland client/protocol development files. It reuses the real xdg-shell
client from `tools/ipc-smoke` and supports 2–128 windows. Try eight workspaces
and 128 windows as a second workload. Each process uses a private runtime
directory, disables animation and XWayland, and terminates after the run.

Both native columns and a script returning every tiled window are measured.
Each ABBA round runs baseline, candidate, candidate, baseline in fresh processes.
After mapping and distributing windows, the runner warms 128 repeated
`LayoutSwitch` requests, then repeats the same request for the measurement.
It checks window/workspace membership and the exact relayout sample count.
There is no event-stream subscriber.

Add `--operation move-window` to warm and measure repeated `MoveWindowRight`
actions instead. This exercises tiled-order changes and incremental Space
restacking; it requires at least two windows per workspace. The default
`layout-switch` workload keeps membership and stacking stable, exercising the
unchanged Space path and workspace-scoped arrangement. Compare one workspace
against eight to distinguish Space savings from reduced arrangement scope.
Keep pending-configure and JavaScript-budget fixes identical in both binaries.

Results use deltas of P0 `layout.relayout.samples` and `total_ns`, with full
before/after metrics, binary hashes, and environment information saved in the
printed artifact directory.
Per-run means are averaged for the summary; recent percentiles are not
subtracted. The relayout interval includes the existing configure-transaction
and Space synchronization paths. It excludes IPC round-trip time, scene
construction, and hardware presentation; it cannot establish frame-latency or
native DRM smoothness gains. In particular, the shared rendering view change
is not measured by this headless workload.
