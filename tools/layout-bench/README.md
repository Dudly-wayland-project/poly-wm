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

By default, native columns and a script returning every layout participant are measured.
Each ABBA round runs baseline, candidate, candidate, baseline in fresh processes.
After mapping and distributing windows, the runner warms 128 repeated
`LayoutSwitch` requests, then repeats the same request for the measurement.
It checks window/workspace membership and the exact relayout sample count.
There is no event-stream subscriber.

Select workloads with `--layouts columns scripted floating floating-partial
floating-empty`. The floating workloads return, respectively, every
participant's saved geometry, every other participant's geometry, or no
rectangles. The runner checks their category and layout membership before
measurement. Baselines must support the selected layouts: a binary from before
floating categories existed cannot serve as a floating-layout baseline.
For standalone costs of new layouts, omit `--baseline`:

```sh
python3 tools/layout-bench/bench.py --candidate target/release/poly \
  --layouts floating floating-partial floating-empty \
  --windows 128 --workspaces 8 --requests 4000 --rounds 4
```

Standalone runs use one candidate process per layout and round and report raw
costs, without claiming an improvement. Full before/after metrics and the exact
sample-count assertions are preserved in both modes.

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
