# IPC protocol

Poly exposes a Unix-domain socket for status bars, scripts and the `poly msg`
command. The protocol is newline-delimited JSON: every request is one JSON value
on one line, and every request receives exactly one reply line. A client can
then subscribe to a stream of state changes.

This document describes the wire protocol. For configuration, see
[config.md](config.md).

## Socket discovery

The compositor creates one socket per session:

```text
$XDG_RUNTIME_DIR/poly.$WAYLAND_DISPLAY.$PID.sock
```

For example, `wayland-1` in `/run/user/1000` with PID 4242 produces:

```text
/run/user/1000/poly.wayland-1.4242.sock
```

Poly exports the exact path as `POLY_SOCKET` to every process it starts. A
client normally just reads that variable:

```sh
poly socket
printf '%s\n' "$POLY_SOCKET"
```

Every request, including event subscriptions, opens a new connection to this
path. The socket is a same-user control channel. Its access is protected by
`$XDG_RUNTIME_DIR` and the process umask; treat it like the Wayland socket and
do not expose it to other users.

## Framing and limits

- Requests and replies are UTF-8 JSON, one value per line.
- The newline (`\n`) is the only frame delimiter. There is no length prefix.
- One request produces one reply, in order.
- Empty lines are ignored.
- A request line larger than 256 KiB causes the compositor to disconnect the
  client.
- A client that stops reading is disconnected once 64 queued messages have
  accumulated. Rendering never blocks on a slow socket.
- Malformed JSON or an unknown variant produces an `{"Err":"..."}` reply. The
  connection stays open unless the request exceeded the size limit.
- Closing the socket ends the conversation. A subsequent client should
  reconnect and (for live state) request a new event stream.

Strings, objects and arrays follow the JSON types in the tables below. Serde's
externally tagged enum representation is used throughout: unit variants are
plain strings, and data-carrying variants are single-key objects.

## Request and reply envelope

A reply is a JSON `Result`:

```json
{"Ok":"Handled"}
{"Ok":{"Version":"0.1.0"}}
{"Err":"malformed request: unknown variant `frobnicate`"}
```

The successful payload is the `Response` variant. The error payload is a
human-readable string; clients should treat it as diagnostic text, not parse
it.

### Requests

| Request | Wire form | Successful reply payload |
| --- | --- | --- |
| Version | `"Version"` | `{"Version":"0.1.0"}` |
| Outputs | `"Outputs"` | `{"Outputs":{...}}` |
| Workspaces | `"Workspaces"` | `{"Workspaces":[...]}` |
| Windows | `"Windows"` | `{"Windows":[...]}` |
| FocusedWindow | `"FocusedWindow"` | `{"FocusedWindow":{...}}` or `{"FocusedWindow":null}` |
| FocusedOutput | `"FocusedOutput"` | `{"FocusedOutput":"eDP-1"}` or `{"FocusedOutput":null}` |
| XwaylandStatus | `"XwaylandStatus"` | `{"XwaylandStatus":{...}}` |
| Metrics | `"Metrics"` | `{"Metrics":{...}}` |
| Action | `{"Action":<action>}` | `"Handled"` |
| ReloadConfig | `"ReloadConfig"` | `"Handled"` |
| OutputConfig | `{"OutputConfig":{"output":"eDP-1","action":<output action>}}` | `{"OutputConfigChanged":"Applied"}` |
| LayoutSwitch | `{"LayoutSwitch":{"output":"eDP-1","name":"dwindle"}}` | `"Handled"` |
| EventStream | `"EventStream"` | `"Handled"`, then events |

Each table row shows the payload inside the `Ok` wrapper. For example, a
`Version` request is answered with:

```json
{"Ok":{"Version":"0.1.0"}}
```

and a malformed request with:

```json
{"Err":"malformed request: ..."}
```

`ReloadConfig` returns `"Handled"` even when the new file has errors. A failed
load leaves the previous configuration active (or the built-in defaults at
startup); observe `ConfigLoaded.failed` on an event stream, check the log, or
look at the on-screen Toast. `Action` also returns `"Handled"` without reporting
whether the action changed anything; actions that need a window do nothing when
no window is focused.

`OutputConfig` and `LayoutSwitch` can fail in ways the reply describes:

- `OutputConfigChanged` is `"Applied"`, `"OutputWasMissing"` or `"Rejected"`.
  A rejected change (an unsupported mode, for example) is not applied and the
  output keeps its previous value. All runtime output changes are temporary.
- `LayoutSwitch` returns `Err("no output named ...")` or
  `Err("no output has focus")` when it cannot resolve the target, and
  `Err("no layout named ... is configured")` for an unknown layout. A `null`
  output means "the focused output".

Runtime output changes are not written back to `config.js`; `reload-config`
restores the file's values. Raw examples:

```text
{"OutputConfig":{"output":"eDP-1","action":{"Scale":1.5}}}
{"Ok":{"OutputConfigChanged":"Applied"}}

{"LayoutSwitch":{"output":null,"name":"columns"}}
{"Ok":"Handled"}
```

## Code examples

Using `socat`:

```sh
printf '"Version"\n' | socat - UNIX-CONNECT:"$POLY_SOCKET"
# {"Ok":{"Version":"0.1.0"}}

printf '"Windows"\n' | socat - UNIX-CONNECT:"$POLY_SOCKET"
# {"Ok":{"Windows":[]}}

printf '{"Action":{"Spawn":{"command":["foot"]}}}\n' \
    | socat - UNIX-CONNECT:"$POLY_SOCKET"
# {"Ok":"Handled"}
```

A minimal client:

```python
import os
import socket

sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
sock.connect(os.environ["POLY_SOCKET"])
sock.sendall(b'"FocusedOutput"\n')
print(sock.makefile("r").readline().strip())
sock.close()
```

Requesting the event stream and reading every line:

```python
import os
import socket

sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
sock.connect(os.environ["POLY_SOCKET"])
sock.sendall(b'"EventStream"\n')
for line in sock.makefile("r"):
    print(line.strip())
```

The first line is the `{"Ok":"Handled"}` reply. Every following line is one
event.

## Data types

### `Output`

Serialized representation of one connected output. Coordinate pairs are JSON
arrays, not objects.

```json
{
  "name": "eDP-1",
  "make": "BOE",
  "model": "0x095f",
  "serial": null,
  "physical_size": [344, 194],
  "position": [0, 0],
  "logical_size": [1920, 1080],
  "scale": 1.0,
  "current_mode": {"width": 1920, "height": 1080, "refresh": 60000},
  "modes": [
    {"width": 1920, "height": 1080, "refresh": 60000},
    {"width": 1920, "height": 1080, "refresh": 48000}
  ]
}
```

| Field | Type | Meaning |
| --- | --- | --- |
| `name` | string | Output name (`eDP-1`, `headless`, `winit`, ...). |
| `make`, `model` | string | Vendor and model reported by the backend. |
| `serial` | string or null | Serial number, when the backend reports one. |
| `physical_size` | `[width, height]` or null | Physical size in millimetres. |
| `position` | `[x, y]` | Position in compositor coordinates. |
| `logical_size` | `[width, height]` | Output geometry in logical pixels, as a fullscreen window would see it. |
| `scale` | number | Fractional scale. |
| `current_mode` | `Mode` or null | Mode currently driving the output. |
| `modes` | array of `Mode` | Supported modes, preferred first. |

`Mode` fields are `width` and `height` in pixels and `refresh` in millihertz
(`60000` means 60 Hz). Configuration files use Hz; the IPC protocol uses
millihertz.

### `Window`

```json
{
  "id": 3,
  "title": "Terminal",
  "app_id": "foot",
  "is_focused": true,
  "is_floating": false,
  "is_layout_managed": true,
  "is_minimized": false,
  "is_maximized": false,
  "fullscreen": null,
  "output": "eDP-1",
  "workspace": 1
}
```

| Field | Type | Meaning |
| --- | --- | --- |
| `id` | integer | Stable id for the lifetime of the compositor process. Do not persist it across restarts. |
| `title` | string or null | Client title. |
| `app_id` | string or null | Client app id. |
| `is_focused` | bool | Whether the window holds keyboard focus. |
| `is_floating` | bool | Whether the window uses floating geometry and interactions. True for floating-layout participants and independent floating windows; independent of fullscreen. |
| `is_layout_managed` | bool, or absent | Whether the window participates in its workspace layout. Current compositors always send a bool. Older compositors omit this field; infer `!is_floating` in that case. |
| `is_minimized` | bool | Whether the window is minimized. It keeps its `workspace` and `is_floating`, but the layout does not place it and it is not drawn. Omitted by older compositors, so treat a missing field as `false`. |
| `is_maximized` | bool | Whether the window is maximized to the output work area. Keeps workspace, layout membership and floating restore geometry. Defaults to `false` when reading an older compositor. Retained while fullscreen temporarily overrides its geometry. |
| `fullscreen` | `"Fullscreen"`, `"Windowed"` or null | Fullscreen mode. `"Windowed"` means the client believes it is fullscreen while the layout still places it. |
| `output` | string or null | Output the window is on. |
| `workspace` | integer or null | 1-based workspace index in that output's stack. |

### `Workspace`

```json
{
  "index": 1,
  "output": "eDP-1",
  "is_active": true,
  "is_focused": true,
  "active_window_id": 3,
  "layout": "columns",
  "layout_kind": "tiling"
}
```

| Field | Type | Meaning |
| --- | --- | --- |
| `index` | integer | 1-based position in the output's vertical workspace stack. |
| `output` | string or null | Owning output. |
| `is_active` | bool | Whether this workspace owns its output's screen. |
| `is_focused` | bool | Whether it is the active workspace of the focused output. |
| `active_window_id` | integer or null | Window the workspace would focus when entered. |
| `layout` | string | Layout arranging this workspace. |
| `layout_kind` | `"tiling"` or `"floating"` | Layout's geometry, interaction and error-fallback category. Absent on older compositors; default to `"tiling"`. |

Workspaces have no stable ids. Identify one by output name and 1-based index.
Moving workspaces changes indices.

A floating-layout participant has `is_floating: true` and
`is_layout_managed: true`. An independent floating window has `is_floating: true`
and `is_layout_managed: false`; `ToggleFloating` switches between these states
without changing the workspace's `layout_kind`. A tiling participant has
`is_floating: false` and `is_layout_managed: true`. Minimized windows retain
membership and report category changes on configuration reload too.

### `XwaylandStatus`

```json
{
  "enabled": true,
  "configured": true,
  "display": ":2",
  "running": false,
  "on_demand": true,
  "satellite_path": "xwayland-satellite"
}
```

| Field | Type | Meaning |
| --- | --- | --- |
| `enabled` | bool | X11 sockets exist and children receive `DISPLAY`. False also means setup failed despite being configured. |
| `configured` | bool | Whether `xwayland.enable` was true. |
| `display` | string or null | `DISPLAY` value for child processes, when set up. |
| `running` | bool | Whether an `xwayland-satellite` process is running now. |
| `on_demand` | bool | Effective activation mode; a failing keep-running satellite falls back to on-demand. |
| `satellite_path` | string | Program that is started. |

### `Metrics`

Frame, presentation, layout, capture and callback costs. `poly msg metrics`
prints a readable summary; `poly msg metrics --json` returns the Metrics object.
The socket reply is still `{"Ok":{"Metrics":{...}}}`. Existing fields and
request spellings are preserved; added fields default when reading older replies.

Durations ending in `_us` are **microseconds**. All other timing summaries use
**nanoseconds**, including timestamps on `CLOCK_MONOTONIC`. `uptime_ns` is time
since compositor startup, useful for calculating rates between two snapshots.
No sampling timer, new thread or GPU query is used. Recording a timing sample
does not allocate; bounded histories are sorted only when Metrics is requested.

#### Shared timing summaries

`TimingMetrics` is used for each named timing probe below:

```json
{
  "samples": 200,
  "total_ns": 400000000,
  "last_ns": 1800000,
  "max_ns": 12000000,
  "mean_ns": 1950000,
  "p95_ns": 4100000,
  "p99_ns": 8100000
}
```

`samples`, `total_ns` and `max_ns` cover the lifetime of that probe. `last_ns`
is its latest observation; `mean_ns`, `p95_ns` and `p99_ns` cover its latest
**128 samples** (about two seconds at 60 samples/s, not a fixed time window).
Percentiles use the rounded index `round((n - 1) * fraction)` in sorted history.
Empty histories report zero; check `samples` to distinguish absence from a fast
call. A probe which did not run keeps its previous last value. Integer duration
conversions saturate at the wire type's maximum.

#### Output costs and legacy counters

| Field under `outputs.<name>` | Meaning |
| --- | --- |
| `frames_submitted` | Frames accepted by the backend; not proof of hardware presentation. |
| `frames_no_damage` | Render attempts with no damage, not presented. |
| `frames_skipped` | Attempts producing no frame, including a paused device or waiting for the nested host. |
| `frames_late` | **Legacy submission-gap estimate**: more than 1.5 scheduler intervals, excluding gaps over 500 ms. Preserved for compatibility; neither actual stutter nor a missed-refresh count. |
| `since_last_frame_us` | Age of the last submission when the request was answered. |
| `last_render_us` | Latest backend render call, including no-damage/skipped calls. |
| `mean_render_us`, `p95_render_us`, `p99_render_us` | Latest 128 **submitted** render-call durations. |
| `last_sync_wait_us` | Explicit blocking GPU wait in the most recent render attempt; reset to zero when that attempt did not wait. |
| `worst_sync_wait_us` | Longest explicit wait since startup. |
| `render` | Timing summary of **all** backend render attempts. |
| `scene` | Display element construction, including shader/cache preparation. |
| `draw` | CPU wall time in Smithay rendering/damage/plane-selection operations, including failed operations. This is not GPU execution time. |
| `submit` | CPU wall time in KMS queueing or nested submission, including failed attempts. |
| `sync_wait` | Timing summary of actual explicit GPU waits; frames with no wait add no sample. |
| `gpu` | Timing summary of GPU execution per frame, from submission to the KMS fence signalling. Polled without blocking the event loop, so a fence still in flight adds no sample. |
| `gpu_slow_frames` | Frames submitted while the previous frame's KMS fence had not yet signalled: the GPU was still drawing when the next frame was due. This is the count that grows on a GPU too weak for the frame. |

`scene`, `draw`, `submit` and `sync_wait` are contained in `render`. They need not
sum to it: renderer binding, feedback collection and other bookkeeping remain
in the enclosing call. A no-damage attempt can still build a scene and perform
damage checks. Outputs are forgotten when unplugged; their counters restart on
reconnection. A long `draw` can include driver blocking, but these CPU probes
cannot determine the GPU's own execution time or client preparation latency:
that is what `gpu` and `gpu_slow_frames` are for, measured from the fence
handed to KMS rather than from CPU command issuing.

#### Actual presentation

`outputs.<name>.presentation` separates actual DRM events from estimates:

| Field | Meaning |
| --- | --- |
| `drm_presented` | Completed DRM frames with a nonzero monotonic hardware timestamp. |
| `drm_fallback` | Completed DRM frames lacking that timestamp; handler time is not used as hardware time. |
| `estimated_vblanks` | Estimated-VBlank timer callbacks, including callbacks which release queued work. |
| `nested_host_frames` | Winit host redraw boundaries; these are not actual presentation feedback. |
| `headless_frames` | Synthetic headless frame boundaries. |
| `last_timestamp_ns`, `last_sequence` | Hardware time and raw 32-bit DRM sequence of the latest completed DRM frame; null on fallback. Sequence zero is valid at wraparound. |
| `last_sequence_delta` | Wrapping delta for the latest comparable pair; null without a comparable predecessor. |
| `last_target_ns` | Animation sampling target stored for the successfully queued frame, on `CLOCK_MONOTONIC`; not a KMS deadline. |
| `last_prediction_error_ns` | Signed actual-minus-target error: positive is late, negative is early; null without a target/hardware time. |
| `refresh_interval_ns`, `vrr` | Nominal interval and VRR state captured at submission. The interval uses the mode's real refresh rate, without the scheduler's 30–240 Hz clamps; null when unknown. |
| `idle_intervals` | Gaps over 500 ms outside the same continuous animation epoch, excluded from interval histories. |
| `discontinuities` | Non-increasing timestamps, duplicate/backward sequences or inconsistent fixed-refresh sequence changes, excluded from interval histories. |
| `animation_frames_late` | Fixed-refresh animation intervals over 1.5 nominal slots with sequence delta greater than one. |
| `animation_missed_refreshes` | Sum of sequence delta minus one across those late animation intervals. |
| `fixed_intervals` | Timing summary of comparable, non-idle fixed-refresh presentation spacing. |
| `vrr_intervals` | Separate timing summary of comparable, non-idle VRR presentation spacing. |
| `animation_intervals` | Fixed-refresh spacing when both submissions share one layout/Toast animation epoch. |
| `prediction_error` | Absolute target error summary for fixed-refresh frames. |
| `vrr_prediction_error` | Separate absolute target error summary for VRR frames. |

Only actual DRM timestamps form presentation intervals. Fallback timestamps,
estimated boundaries, session pauses and mode/VRR changes break continuity.
The first frame after a break contributes no interval. Sequence wraparound is
supported. A gap between different animation epochs does not count as a missed
animation refresh. A stall over 500 ms **within the same animation** remains in
the animation history instead of being hidden as idle time.

Animation epochs follow the existing **compositor-wide layout/Toast animation
flag**. An animation on another output can therefore qualify an interval; this
is a conservative baseline until scheduling becomes output-specific. Client
video, animated cursor sprites and time-dependent shaders are not classified as
layout animation. General fixed-refresh spacing includes on-demand client
updates, so a 30 fps video's 33 ms spacing on a 60 Hz monitor is not itself
evidence of compositor stutter. Under VRR, variable spacing is intentional and
**never** increments fixed-refresh missed-frame counters. The VRR sampling
target is generally "now", so VRR prediction error also includes production and
presentation latency. Cold-start/fallback clock predictions may be imprecise;
prediction error alone does not prove a dropped frame.

#### Maintenance, layout, IPC and capture

| Field | Meaning |
| --- | --- |
| `loop_time.iterations` | Completed post-dispatch callbacks. |
| `loop_time.total` | Complete callback before calloop returns to dispatch. |
| `loop_time.maintenance` | Output config, capture-session refresh, popup grabs, lock/focus maintenance, IPC events and idle inhibition. Contains `capture` and `ipc` below. |
| `loop_time.capture` | Capture-session maintenance, including deferred SHM readback attempts. |
| `loop_time.ipc` | Event-stream snapshot/diff/notification maintenance. |
| `loop_time.update` | Space refresh, layout tick and popup cleanup. |
| `loop_time.render` | Rendering all queued outputs. |
| `loop_time.flush` | Flushing Wayland clients. |
| `loop_time.last_total_ns`, `worst_total_ns` | Latest and slowest **complete post-dispatch callback**. These now include maintenance before client refresh, which older versions omitted. |
| `loop_time.last_update_ns`, `last_render_ns`, `last_flush_ns` | Latest duration of the corresponding phase, preserving their earlier boundaries. |
| `loop_time.worst_phase` | Dominant outer phase of the worst callback: `maintenance`, `update`, `render` or `flush`. |
| `layout.relayout` | Full relayout calls, including JavaScript layout evaluation and space updates, whether invoked during dispatch or maintenance. |
| `layout.tick` | Layout ticks, including any requested relayout. |
| `ipc_requests` | Request parsing, handling, reply serialization and enqueueing during dispatch, including initial EventStream snapshots. Excludes socket I/O. The current Metrics reply contains the cost of earlier requests, not itself. |
| `capture.frames`, `unchanged`, `deferred`, `dmabuf_frames`, `failed` | Capture attempts after scene construction and their initial outcomes. Deferred means queued, not yet completed. |
| `capture.bytes_read_back` | SHM readback bytes, including successfully completed deferred frames. DMA-BUF frames copy no bytes here. |
| `capture.last_time_us`, `mean_time_us` | Latest and lifetime mean work duration after capture scene construction; deferred completion is separate. |
| `capture.scene` | Capture element construction or lookup of the iteration's cached elements. |
| `capture.work` | Initial capture work after scene construction, including failures. |
| `capture.readback` | Deferred readback attempts, including readiness polls and failures. |
| `capture.deferred_latency` | Time from deferring a capture to successful completion, including GPU progress and time between event-loop polls; not pure GPU time. |
| `capture.readback_completed`, `readback_failed` | Successfully completed deferred frames and failed readback attempts. |

The callback probe excludes calloop event-source dispatch and its blocking
wait. Layout, capture and IPC request probes can also run during dispatch, and
overlap whichever callback contains them; **do not sum nested probes**. CPU
readback time does not include time the GPU spends working between polls.
These measurements cannot directly give input-to-photon latency or the cost of
every input/protocol event handler.

#### Collecting comparable baselines

Use the same release build profile, config, effects, outputs, modes and VRR
setting on both revisions. Test idle/cursor motion, dragging/resizing,
workspace animation, client scrolling/video and capture separately; repeat on
mixed-refresh outputs. Preserve which backend and capture buffer type were used.
Warm the intended scene before collecting at least 128 relevant samples; small
sample counts cannot give a useful tail percentile. Restart between independent
scenarios when lifetime maxima or counters must be compared directly.

```sh
poly msg metrics --json > before.json
# Exercise one repeatable scenario, then take another snapshot.
poly msg metrics --json > after.json
```

For cumulative counters and timing totals, use `after - before`, with
`(after.uptime_ns - before.uptime_ns) / 1e9` as elapsed seconds. An interval mean
cost is `delta(total_ns) / delta(samples)` when the sample count is nonzero.
**Do not subtract percentiles, maxima, last values or recent-history means**;
they are snapshot summaries. Check counters and output names for restarts or
hotplug before subtracting. A subscriber or frequent Metrics polling itself
adds work, so keep polling and event subscriptions identical in A/B runs.
Hardware presentation baselines require a native DRM session. Headless and
nested runs validate collection and IPC, not actual scanout smoothness.

### `OutputConfigChanged`

One of the strings `"Applied"`, `"OutputWasMissing"` or `"Rejected"`.

## Actions

The action vocabulary is shared with `config.js` and `poly msg action`. JSON
uses the Rust variant names (PascalCase); the configuration and the command line
use kebab-case. For example, `"CloseWindow"` on the wire is `close-window` in
configuration and `poly msg action close-window` on the command line, and the
configuration form `{ spawn: ["foot"] }` becomes:

```json
{"Spawn":{"command":["foot"]}}
```

Actions without fields are JSON strings:

```text
"Quit"
"CloseWindow"
"ReloadConfig"
"FocusNext"
"FocusPrev"
"FocusLeft"
"FocusRight"
"FocusUp"
"FocusDown"
"MoveWindow"
"ResizeWindow"
"MoveWindowLeft"
"MoveWindowRight"
"MoveWindowUp"
"MoveWindowDown"
"ToggleFloating"
"ToggleFullscreen"
"ToggleWindowedFullscreen"
"CycleLayout"
"FocusWorkspaceUp"
"FocusWorkspaceDown"
"MoveWindowToWorkspaceUp"
"MoveWindowToWorkspaceDown"
"MoveWorkspaceUp"
"MoveWorkspaceDown"
```

Actions with fields:

| JSON form | Meaning |
| --- | --- |
| `{"Spawn":{"command":["foot","-e","top"]}}` | Run an argv directly. The array must not be empty. |
| `{"SpawnShell":{"command":"foot -e top"}}` | Run a shell command line. |
| `{"SetLayout":{"name":"dwindle"}}` | Switch the active workspace to a named layout. |
| `{"FocusWorkspace":{"index":2}}` | Focus workspace 2 (1-based), creating it if needed. |
| `{"FocusWindow":{"id":3}}` | Focus a window by id. Ids are valid only while this compositor process runs. |
| `{"MinimizeWindow":{"id":3}}` or `{"MinimizeWindow":{}}` | Minimize a window by id, or the focused window. |
| `{"ToggleMaximized":{"id":3}}` or `{"ToggleMaximized":{}}` | Maximize or restore a window by id, or the focused window. CLI: `poly msg action toggle-maximized [id]`. |
| `{"RestoreWindow":{"id":3}}` or `{"RestoreWindow":{}}` | Restore and focus a window by id, or the most recently minimized window of the active workspace. |
| `{"MoveWindowToWorkspace":{"index":2}}` | Move the focused window to workspace 2 and follow it. |
| `{"LayoutAction":{"name":"focus-left","args":[]}}` | Invoke an action declared by the active workspace's JavaScript layout. |

`LayoutAction` is the generic entry point for layout-defined actions. The name
and arguments are passed to the active layout's `actions` table; an unknown name
is reported in the log and does nothing. `args` is optional and defaults to an
empty list. Layout-scoped keybindings use the same action internally, but the
configuration loader already checks their names against the layout.

A complete action request wraps the action in the `Action` variant:

```json
{"Action":"CloseWindow"}
{"Action":{"FocusWorkspace":{"index":2}}}
```

### Output actions

`OutputConfig.action` uses the same externally tagged representation:

```json
{"Scale":1.5}
{"Mode":{"width":1920,"height":1080,"refresh":60000}}
{"Position":{"x":1920,"y":0}}
```

- `Scale` takes a fractional scale.
- `Mode.refresh` is in millihertz and may be `null` to choose the preferred mode
  of that size.
- `Position` is in logical pixels.

## Events

Send `"EventStream"` once on a fresh connection. The reply is always
`{"Ok":"Handled"}`; the connection then becomes a one-way event stream. Further
request lines on it are ignored, so use a second connection for queries and
actions.

The stream begins with a full snapshot in this exact order:

1. `WorkspacesChanged`
2. `WindowsChanged`
3. `OutputsChanged`
4. `ConfigLoaded`

It then sends incremental events as the compositor state changes. The sequence
looks like this (payloads abbreviated):

```json
{"Ok":"Handled"}
{"WorkspacesChanged":{"workspaces":[...]}}
{"WindowsChanged":{"windows":[...]}}
{"OutputsChanged":{"outputs":[...]}}
{"ConfigLoaded":{"failed":false}}
{"WindowOpenedOrChanged":{"window":{...}}}
{"WindowFocusChanged":{"id":3}}
```

The four snapshot events are always sent, including when their arrays are
empty. Reconnecting is the intended way to resynchronize
after a client has missed events.

### Event variants

| Event | Payload | Meaning |
| --- | --- | --- |
| `WorkspacesChanged` | `{"workspaces":[Workspace,...]}` | Full workspace state. Sent at stream start, when the stack shape changes, or when active/focused workspaces change. |
| `WorkspaceActiveWindowChanged` | `{"output":"eDP-1","index":1,"active_window_id":3}` | The window a workspace would focus changed. |
| `WindowsChanged` | `{"windows":[Window,...]}` | Full window state. Sent in the opening snapshot and after changes whose window order cannot be reproduced by the per-window events below. |
| `WindowOpenedOrChanged` | `{"window":Window}` | A window mapped or a non-focus property changed (title, app id, output, workspace, floating/fullscreen/minimized flags, ...). |
| `WindowClosed` | `{"id":3}` | A window disappeared. |
| `WindowFocusChanged` | `{"id":3}` or `{"id":null}` | Keyboard focus moved, or was cleared. |
| `FloatingChanged` | `{"id":3,"floating":true}` | A window started or stopped using floating geometry and interactions, including layout-category changes. |
| `FullscreenChanged` | `{"id":3,"fullscreen":"Fullscreen"}` or `{"id":3,"fullscreen":null}` | Fullscreen mode changed; `null` means windowed. |
| `LayoutChanged` | `{"output":"eDP-1","workspace_index":1,"name":"free","kind":"floating"}` | A workspace switched layouts, or a reload changed the category under the same name. Default a missing `kind` to `"tiling"`. Both `output` and `workspace_index` may be `null` in the type; the compositor currently sends both when known. |
| `OutputsChanged` | `{"outputs":[Output,...]}` | Full output state. Sent as part of the opening snapshot; later changes use `OutputAdded`, `OutputRemoved` and `OutputChanged`. |
| `OutputAdded` | `{"output":Output}` | An output appeared. |
| `OutputRemoved` | `{"name":"eDP-1"}` | An output disappeared. |
| `OutputChanged` | `{"output":Output}` | The output's mode, scale, position or other reported properties changed. |
| `ConfigLoaded` | `{"failed":false}` | A configuration load finished. `true` means the file had errors: on reload the previous configuration stays active, and at startup the built-in defaults remain in use. |

Maximize and restore emit `WindowOpenedOrChanged` with `is_maximized`; they do
not change `is_floating` or emit a separate maximize event. Existing event
variants and action spellings remain unchanged.

`WindowOpenedOrChanged` excludes the focus flag. A focus change is a separate
`WindowFocusChanged`; a window that starts floating also produces
`FloatingChanged`, and a fullscreen change also produces `FullscreenChanged`.
Changing only layout participation inside a floating layout produces
`WindowOpenedOrChanged` with the new `is_layout_managed`, without a redundant
`FloatingChanged`. Applying `LayoutChanged` updates both `layout` and
`layout_kind`. Initial snapshots and subsequent diffs carry the same fields.
Per-window updates retain existing array positions and append new windows. When
the compositor's list order changes in another way, it sends `WindowsChanged`
after the narrow events so the replica also reproduces that order. This list is
workspace participant order followed by independent floating windows; it does
not expose focus-driven stacking within a floating layout.
Minimizing and restoring a window have no dedicated event: they arrive as
`WindowOpenedOrChanged` with `is_minimized` set. Consumers that need a coherent
view of one object should use the event for that object rather than assuming
multiple state slices are updated atomically.

The event stream starts from a baseline kept by the compositor. A new client
receives the current snapshot immediately, even if it connected long after
startup. Once the stream is connected, events are generated by diffing against
that baseline, so changes to the state exposed by these types are reported no
matter whether they came from IPC, keybindings, configuration reloads or
backend hotplug. Window geometry is not part of this state model, so a layout
changing rectangles does not produce a geometry event.

Window, workspace and output snapshots are invalidated separately, and changes
within one dispatch batch are coalesced before the existing snapshot diff runs.
Focus changes are checked on each subscribed refresh using window ids and output
handles. Pointer motion within the same focused output and geometry-only
animation ticks do not rebuild event-stream snapshots. Direct queries still
read the live state. Before a new subscriber receives its initial snapshot,
pending differences are sent to existing subscribers so none lose an update.

A slow event client that cannot keep up is disconnected rather than allowed to
stall the compositor. Reconnect and request the stream again to get a fresh
snapshot. Query connections only queue replies to requests they sent, so a
normal query client is not affected by event-stream backpressure.

## `poly msg`

`poly msg` is a convenience front end over this protocol. Without `--json` it
prints human-readable text; that format is for people and may change. Pass
`--json` for the payload as machine-readable JSON:

```sh
poly msg version
poly msg outputs
poly msg workspaces
poly msg windows
poly msg focused-window
poly msg focused-output
poly msg xwayland

poly msg action close-window
poly msg action -- spawn foot -e top
poly msg action focus-workspace 2
poly msg action move-window-to-workspace 3
poly msg action minimize-window
poly msg action restore-window
poly msg action layout-action focus-left
poly msg action layout-action resize-column 0.5

poly msg output eDP-1 scale 1.5
poly msg output eDP-1 mode 1920x1080@60
poly msg output eDP-1 position 1920 0
poly msg layout dwindle --output eDP-1

poly msg event-stream
poly msg --json event-stream
poly socket
```

`poly msg action` accepts kebab-case names and arguments, the same spelling
used in the configuration file. Put `--` before arguments that start with `-`, as in the `spawn`
example above; otherwise clap treats them as `poly msg` options. The
`poly msg output` form follows the CLI spelling:

```sh
poly msg output NAME scale 1.5
poly msg output NAME mode 1920x1080
poly msg output NAME mode 1920x1080@60
poly msg output NAME position X Y
```

`poly msg --json` prints only the successful payload, without the
`{"Ok":...}` envelope:

```sh
$ poly msg --json version
"0.1.0"

$ poly msg --json windows
[]

$ poly msg --json action close-window
null
```

`poly msg --json event-stream` prints one raw event per line; it omits the
initial `Handled` reply. This is the recommended way to consume events from a
shell script:

```sh
poly msg --json event-stream | while IFS= read -r event; do
    printf '%s\n' "$event"
done
```

`poly socket` prints `$POLY_SOCKET`. It must be run in an environment that
inherits the variable, such as a terminal started by Poly. From an unrelated
shell, set `POLY_SOCKET` to the path shown by the path convention above.

## Compatibility

The protocol is versioned only by the compositor version (`Version`) and by
additive evolution:

- New fields are optional or have defaults.
- New request, response and event variants are appended; existing variants are
  not renamed or reordered.
- Clients should ignore fields and variants they do not understand, and should
  not depend on JSON object key order.
- Unknown request variants produce an error, so a client should send only
  requests it knows.
- The human-readable output of `poly msg` is not a stable interface; use
  `--json` for scripts.

For related configuration settings, see [config.md](config.md).
