//! The wire protocol: requests, replies and events (`docs/ipc.md`).
//!
//! Every message is one JSON object on one line. A request is answered with
//! exactly one [`Reply`]; a connection that asked for [`Request::EventStream`]
//! then receives [`Event`]s, one per line, until it goes away.
//!
//! # Backwards compatibility
//!
//! Requests, responses and events may gain new variants and new fields in a
//! patch release. Clients must ignore what they do not know: fields are only
//! ever added as optional (or with `#[serde(default)]`), and variants are only
//! ever appended.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::Action;

/// A request from a client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Request {
    /// Ask for the compositor version.
    Version,
    /// Ask for the connected outputs.
    Outputs,
    /// Ask for the whole workspace stack of every output.
    Workspaces,
    /// Ask for the managed windows.
    Windows,
    /// Ask for the window that currently holds keyboard focus.
    FocusedWindow,
    /// Ask for the output that currently has keyboard focus.
    FocusedOutput,
    /// Ask for the state of the XWayland integration (`xwayland-satellite`).
    XwaylandStatus,
    /// Ask for frame and capture counters.
    ///
    /// Counters are totals, not rates: compare two snapshots for rates. Timing
    /// percentiles summarize bounded recent histories and cannot be subtracted.
    /// Collection uses no timer; requesting a snapshot sorts the histories.
    Metrics,
    /// Run an action from the shared vocabulary (`poly-ipc::Action`).
    Action(Action),
    /// Re-read the configuration from disk.
    ReloadConfig,
    /// Change an output at runtime (scale, mode, position).
    ///
    /// The change is temporary: it is not written back to the configuration
    /// file, and a later `reload-config` may replace it.
    OutputConfig {
        /// Output name, as reported by [`Request::Outputs`].
        output: String,
        /// What to change.
        action: OutputAction,
    },
    /// Switch a workspace to a named layout.
    LayoutSwitch {
        /// Output name; the focused output when omitted.
        output: Option<String>,
        /// Layout name from the configuration.
        name: String,
    },
    /// Start receiving events.
    ///
    /// The reply is [`Response::Handled`], followed by a full snapshot of the
    /// current state (one [`Event::WorkspacesChanged`], [`Event::WindowsChanged`],
    /// [`Event::OutputsChanged`], …), and then by one event per change. No
    /// further requests are read from this connection.
    EventStream,
}

/// What [`Request::OutputConfig`] changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OutputAction {
    /// Set the fractional scale (`1.0`, `1.5`, `2.0`, …).
    Scale(f64),
    /// Switch to one of the modes the output reports in [`Output::modes`].
    ///
    /// `refresh` disambiguates modes that share a size; when omitted, the
    /// output's preferred mode of that size is used.
    Mode {
        /// Pixels.
        width: u16,
        /// Pixels.
        height: u16,
        /// Refresh rate in millihertz; any mode of that size when omitted.
        refresh: Option<u32>,
    },
    /// Move the output to a compositor-space position.
    Position {
        /// Horizontal position in logical pixels.
        x: i32,
        /// Vertical position in logical pixels.
        y: i32,
    },
}

/// A successful reply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Response {
    /// A request that needs no data was handled.
    Handled,
    /// Compositor version string.
    Version(String),
    /// Connected outputs, keyed by output name.
    Outputs(HashMap<String, Output>),
    /// The workspace stack of every output, in output order.
    Workspaces(Vec<Workspace>),
    /// The managed windows, back to front per output.
    Windows(Vec<Window>),
    /// The focused window, or `None` when no window has the keyboard.
    FocusedWindow(Option<Window>),
    /// The name of the focused output, or `None` when there is no output.
    FocusedOutput(Option<String>),
    /// Outcome of [`Request::OutputConfig`].
    OutputConfigChanged(OutputConfigChanged),
    /// The XWayland integration, for [`Request::XwaylandStatus`].
    XwaylandStatus(XwaylandStatus),
    /// Frame and capture counters, for [`Request::Metrics`].
    Metrics(Box<Metrics>),
}

/// Frame and capture counters.
///
/// Legacy output/capture durations ending in `_us` use microseconds. All `_ns`
/// fields and shared timing summaries use nanoseconds. Collection is event-driven;
/// no background sampling timer is involved.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Metrics {
    /// Per-output frame counters, keyed by output name.
    pub outputs: HashMap<String, OutputMetrics>,
    /// Capture counters, across every session.
    pub capture: CaptureMetrics,
    /// Where the event loop spends its time.
    pub loop_time: LoopMetrics,
    /// Time since compositor startup, in nanoseconds, for comparing snapshots.
    #[serde(default)]
    pub uptime_ns: u64,
    /// Layout costs, including work done from event-source handlers.
    #[serde(default)]
    pub layout: LayoutMetrics,
    /// IPC request parsing, action/snapshot handling, serialization and reply
    /// enqueueing during dispatch. Includes the previous Metrics request,
    /// excludes socket I/O and overlaps any layout/capture work it invokes.
    #[serde(default)]
    pub ipc_requests: TimingMetrics,
}

/// Bounded timing summary. Totals cover the process lifetime; percentiles and
/// the mean cover the latest 128 samples. Empty histories report zero.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimingMetrics {
    /// Number of calls recorded since startup.
    pub samples: u64,
    /// Sum of all recorded durations, in nanoseconds.
    pub total_ns: u64,
    /// Most recent duration, in nanoseconds.
    pub last_ns: u64,
    /// Maximum duration since startup, in nanoseconds.
    pub max_ns: u64,
    /// Mean of the recent history, in nanoseconds.
    pub mean_ns: u64,
    /// 95th percentile of the recent history, in nanoseconds.
    pub p95_ns: u64,
    /// 99th percentile of the recent history, in nanoseconds.
    pub p99_ns: u64,
}

/// Layout work can happen both during dispatch and during loop maintenance.
/// These timings overlap the containing callback and must not be added to it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutMetrics {
    /// Complete relayout calls, including script evaluation and space updates.
    pub relayout: TimingMetrics,
    /// Layout ticks, including any relayout they request.
    pub tick: TimingMetrics,
}

/// Actual DRM presentation measurements. Estimated and nested boundaries are
/// counted separately and never enter the hardware timing distributions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PresentationMetrics {
    /// Completed DRM frames with a nonzero monotonic hardware timestamp.
    pub drm_presented: u64,
    /// Completed DRM frames without a usable hardware timestamp.
    pub drm_fallback: u64,
    /// Estimated VBlank timer callbacks (including callbacks with queued work).
    pub estimated_vblanks: u64,
    /// Nested host redraw boundaries; these are not presentation feedback.
    pub nested_host_frames: u64,
    /// Synthetic headless frame boundaries.
    pub headless_frames: u64,
    /// Most recent actual DRM timestamp on CLOCK_MONOTONIC, in nanoseconds.
    pub last_timestamp_ns: Option<u64>,
    /// Most recent DRM sequence, including zero at wraparound.
    pub last_sequence: Option<u32>,
    /// Sequence delta for the most recent comparable pair, with wraparound.
    pub last_sequence_delta: Option<u32>,
    /// Animation sample target for the latest completed DRM frame, in
    /// CLOCK_MONOTONIC nanoseconds; this is not an atomic KMS deadline.
    pub last_target_ns: Option<u64>,
    /// Actual minus target, in signed nanoseconds. Negative means early.
    pub last_prediction_error_ns: Option<i64>,
    /// Nominal mode interval for the latest completed frame, without scheduler
    /// clamping, in nanoseconds; absent when the refresh rate is unknown.
    pub refresh_interval_ns: Option<u64>,
    /// Whether the latest completed frame was submitted under VRR.
    pub vrr: bool,
    /// Gaps over 500 ms outside one continuous animation epoch; excluded from
    /// interval histories. Long stalls within an animation remain measurable.
    pub idle_intervals: u64,
    /// Timestamp/sequence discontinuities; excluded from interval histories.
    pub discontinuities: u64,
    /// Fixed-refresh continuous-animation intervals exceeding 1.5 nominal slots.
    pub animation_frames_late: u64,
    /// Sum of sequence delta minus one for those late animation intervals.
    pub animation_missed_refreshes: u64,
    /// Non-idle, fixed-refresh intervals between actual presentations.
    pub fixed_intervals: TimingMetrics,
    /// Non-idle VRR intervals. No fixed-refresh miss classification is applied.
    pub vrr_intervals: TimingMetrics,
    /// Fixed-refresh intervals whose submissions share one animation epoch.
    /// Layout/Toast animation state is compositor-wide, not output-specific;
    /// client video, animated cursors and time shaders are not classified here.
    pub animation_intervals: TimingMetrics,
    /// Absolute actual-minus-target error for fixed-refresh DRM frames.
    pub prediction_error: TimingMetrics,
    /// Absolute actual-minus-target error under VRR (target is generally now).
    pub vrr_prediction_error: TimingMetrics,
}

/// Event loop phase timing, for [`Metrics::loop_time`].
///
/// A frame that is slow to *reach* the renderer is invisible to any measurement
/// taken at the renderer. These phases cover the complete post-dispatch
/// callback, not calloop event-source handlers or time asleep in dispatch.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LoopMetrics {
    /// Iterations of the event loop callback.
    pub iterations: u64,
    /// Most recent total iteration time, in **nanoseconds**.
    ///
    /// Nanoseconds, not microseconds: an idle iteration is frequently under a
    /// microsecond, and truncating it to whole microseconds made every phase of
    /// a healthy loop report exactly zero.
    pub last_total_ns: u64,
    /// Most recent client-state update cost, in nanoseconds.
    pub last_update_ns: u64,
    /// Most recent frame build and draw cost, in nanoseconds.
    pub last_render_ns: u64,
    /// Most recent client flush cost, in nanoseconds.
    pub last_flush_ns: u64,
    /// Slowest iteration since startup, in nanoseconds.
    pub worst_total_ns: u64,
    /// The phase dominating that worst callback: `"maintenance"`, `"update"`,
    /// `"render"` or `"flush"`.
    pub worst_phase: String,
    /// Complete post-dispatch callback; excludes calloop dispatch and sleep.
    #[serde(default)]
    pub total: TimingMetrics,
    /// Output configuration, capture-session maintenance, focus, IPC and idle
    /// inhibition work before client refresh. Includes `capture` and `ipc`.
    #[serde(default)]
    pub maintenance: TimingMetrics,
    /// Capture-session refresh and deferred readback within maintenance.
    #[serde(default)]
    pub capture: TimingMetrics,
    /// Event-stream snapshot, diff and notification within maintenance.
    #[serde(default)]
    pub ipc: TimingMetrics,
    /// Space refresh, layout tick and popup cleanup.
    #[serde(default)]
    pub update: TimingMetrics,
    /// Backend render calls for queued outputs.
    #[serde(default)]
    pub render: TimingMetrics,
    /// Wayland client flush.
    #[serde(default)]
    pub flush: TimingMetrics,
}

/// Frame counters of one output.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OutputMetrics {
    /// Frames handed to the display.
    pub frames_submitted: u64,
    /// Rendered frames with no damage that were not presented.
    pub frames_no_damage: u64,
    /// Renders that produced no frame (paused session, lost device).
    pub frames_skipped: u64,
    /// Legacy submission-gap estimate: gaps over 1.5 scheduler intervals and
    /// at most 500 ms. Not an actual presentation or missed-refresh count.
    pub frames_late: u64,
    /// Time since the last submitted frame, in microseconds.
    pub since_last_frame_us: u64,
    /// Duration of the most recent render call, in microseconds.
    pub last_render_us: u64,
    /// Mean of the latest 128 submitted render durations, in microseconds.
    pub mean_render_us: u64,
    /// 95th percentile render duration over the recent history, in
    /// microseconds. A hitch shows up here while the mean still looks healthy.
    pub p95_render_us: u64,
    /// Explicit GPU wait in the latest render attempt, in microseconds; zero
    /// when that attempt did not wait.
    ///
    /// Nonzero only on hardware that cannot export a DRM fence: there the
    /// compositor must wait for completion before queueing, and this is where a
    /// weak GPU shows up.
    pub last_sync_wait_us: u64,
    /// Slowest such wait since startup, in microseconds.
    pub worst_sync_wait_us: u64,
    /// 99th percentile of submitted render durations, in microseconds.
    #[serde(default)]
    pub p99_render_us: u64,
    /// All backend render attempts, including no-damage and skipped calls.
    #[serde(default)]
    pub render: TimingMetrics,
    /// Display scene construction, including renderer cache/shader preparation.
    #[serde(default)]
    pub scene: TimingMetrics,
    /// CPU wall time in the backend render/damage operation; not GPU execution.
    #[serde(default)]
    pub draw: TimingMetrics,
    /// CPU wall time queueing/submitting, including failed attempts.
    #[serde(default)]
    pub submit: TimingMetrics,
    /// Explicit blocking GPU waits only; zero-wait frames add no sample.
    #[serde(default)]
    pub sync_wait: TimingMetrics,
    /// GPU execution time per frame, measured from the fence handed to KMS.
    ///
    /// Unlike [`Self::draw`] this runs until the GPU is done, so it is where a
    /// composited frame actually misses the refresh on a weak GPU. Polled
    /// without blocking the event loop, so a still-running fence is not a sample.
    #[serde(default)]
    pub gpu: TimingMetrics,
    /// Frames whose GPU fence had not signalled when a new frame was submitted,
    /// i.e. the GPU was still drawing the previous frame when the next one was due.
    #[serde(default)]
    pub gpu_slow_frames: u64,
    /// Hardware presentation and separately counted synthetic boundaries.
    #[serde(default)]
    pub presentation: PresentationMetrics,
}

/// Capture counters, across every session.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CaptureMetrics {
    /// Frames rendered for a client.
    pub frames: u64,
    /// Frames that found nothing to change and copied nothing.
    pub unchanged: u64,
    /// Frames whose readback was deferred to a later iteration.
    pub deferred: u64,
    /// Frames drawn straight into a client's DMA-BUF, with no readback at all.
    pub dmabuf_frames: u64,
    /// Frames that produced no image at all.
    pub failed: u64,
    /// Bytes copied out of the framebuffer, over the process lifetime.
    pub bytes_read_back: u64,
    /// Duration of the most recent capture, in microseconds.
    pub last_time_us: u64,
    /// Mean capture duration, in microseconds.
    pub mean_time_us: u64,
    /// Capture work after element construction, including failed calls.
    #[serde(default)]
    pub work: TimingMetrics,
    /// Capture scene construction or lookup of the per-iteration element cache.
    #[serde(default)]
    pub scene: TimingMetrics,
    /// Deferred readback attempts, including polls which are not ready yet.
    #[serde(default)]
    pub readback: TimingMetrics,
    /// Time from deferring a capture until successful completion, including
    /// event-loop scheduling and time between GPU readiness polls.
    #[serde(default)]
    pub deferred_latency: TimingMetrics,
    /// Deferred frames successfully completed after the original capture call.
    #[serde(default)]
    pub readback_completed: u64,
    /// Deferred readback attempts which failed.
    #[serde(default)]
    pub readback_failed: u64,
}

/// The state of the XWayland integration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct XwaylandStatus {
    /// Whether X11 is set up: the sockets exist and children get `DISPLAY`.
    ///
    /// `false` also when the configuration asks for it but the setup failed
    /// (`poly` reports the reason in its log and on screen).
    pub enabled: bool,
    /// Whether the configuration asked for X11 at all, i.e. whether `enabled`
    /// being `false` means "switched off" or "failed to start".
    #[serde(default)]
    pub configured: bool,
    /// The `DISPLAY` value children are spawned with, when X11 is set up.
    #[serde(default)]
    pub display: Option<String>,
    /// Whether an `xwayland-satellite` process is running right now.
    pub running: bool,
    /// Whether the satellite is started by the first X11 client (instead of
    /// running from startup on).
    ///
    /// The effective value: a satellite configured to keep running that keeps
    /// failing to start falls back to on-demand activation and reports `true`.
    pub on_demand: bool,
    /// The program that is started.
    pub satellite_path: String,
}

/// What happened to a runtime output change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputConfigChanged {
    /// The change was applied.
    Applied,
    /// No output with that name exists.
    OutputWasMissing,
    /// The output exists but cannot do that (unknown mode, held by the DRM
    /// backend, …); the details are in the log.
    Rejected,
}

/// What the compositor sends back for each request: `{"Ok": …}` or `{"Err": "…"}`.
pub type Reply = Result<Response, String>;

/// One connected output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Output {
    /// Output name (`winit`, `headless`, `eDP-1`, …).
    pub name: String,
    /// Monitor vendor, as reported by the backend.
    pub make: String,
    /// Monitor model, as reported by the backend.
    pub model: String,
    /// Serial number, when the backend reports one.
    #[serde(default)]
    pub serial: Option<String>,
    /// Physical size in millimetres, when known.
    #[serde(default)]
    pub physical_size: Option<(i32, i32)>,
    /// Position in compositor coordinates.
    pub position: (i32, i32),
    /// Logical size in compositor coordinates (mode size ÷ scale).
    pub logical_size: (i32, i32),
    /// Fractional scale.
    pub scale: f64,
    /// The mode currently driving the output.
    pub current_mode: Option<Mode>,
    /// Every mode the output supports, preferred first.
    pub modes: Vec<Mode>,
}

/// One display mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mode {
    /// Pixels.
    pub width: u16,
    /// Pixels.
    pub height: u16,
    /// Refresh rate in millihertz (`60000` = 60 Hz).
    pub refresh: u32,
}

/// Geometry and interaction policy of a named layout.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutKind {
    /// Layout-managed windows use tiled interactions and column fallback.
    #[default]
    Tiling,
    /// Layout-managed windows can move freely and retain omitted geometry.
    Floating,
}

/// One managed window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    /// Stable id, unique for the lifetime of the compositor process.
    pub id: u64,
    /// `xdg_toplevel.set_title`.
    #[serde(default)]
    pub title: Option<String>,
    /// `xdg_toplevel.set_app_id`.
    #[serde(default)]
    pub app_id: Option<String>,
    /// Whether the window holds the keyboard focus.
    pub is_focused: bool,
    /// Whether geometry and interactions use floating policy. This includes
    /// participants of a floating layout, independently of fullscreen state.
    pub is_floating: bool,
    /// Whether the window participates in its workspace layout. `None` when
    /// reading an older compositor; those clients can infer `!is_floating`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_layout_managed: Option<bool>,
    /// Whether the window is minimized.
    ///
    /// A minimized window keeps its workspace assignment and its place in the
    /// window list, but the compositor does not draw it and the layout does not
    /// place it until it is restored. Focusing it restores it.
    #[serde(default)]
    pub is_minimized: bool,
    /// Whether the window occupies its output's usable area, with decorations.
    #[serde(default)]
    pub is_maximized: bool,
    /// Fullscreen mode, when the window is fullscreen.
    #[serde(default)]
    pub fullscreen: Option<FullscreenMode>,
    /// Output the window is on.
    #[serde(default)]
    pub output: Option<String>,
    /// 1-based workspace number inside that output's stack.
    #[serde(default)]
    pub workspace: Option<usize>,
}

/// How a window is fullscreen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FullscreenMode {
    /// The compositor gave the window the whole output.
    Fullscreen,
    /// The client thinks it is fullscreen; the layout still places it.
    Windowed,
}

/// One workspace of one output.
///
/// Workspaces have no stable ids: they are identified by the output they live
/// on plus their 1-based index in that output's vertical stack.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    /// 1-based index in the output's stack.
    pub index: usize,
    /// Output name.
    #[serde(default)]
    pub output: Option<String>,
    /// Whether this workspace owns its output's screen.
    pub is_active: bool,
    /// Whether this workspace also has the keyboard focus (it is the active
    /// workspace of the focused output).
    pub is_focused: bool,
    /// The window the workspace would focus when entered.
    #[serde(default)]
    pub active_window_id: Option<u64>,
    /// Name of the layout arranging this workspace.
    pub layout: String,
    /// Interaction and fallback policy; older compositors only had tiling.
    #[serde(default)]
    pub layout_kind: LayoutKind,
}

/// Something that happened in the compositor, for [`Request::EventStream`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    /// The full workspace state; the first event of a stream, and after any
    /// change that cannot be expressed with a narrower event.
    WorkspacesChanged {
        /// Every workspace of every output.
        workspaces: Vec<Workspace>,
    },
    /// A workspace changed which window it would focus.
    WorkspaceActiveWindowChanged {
        /// Output name.
        output: String,
        /// 1-based index.
        index: usize,
        /// The new window, if any.
        active_window_id: Option<u64>,
    },
    /// The full window state; the first window event of a stream.
    WindowsChanged {
        /// Every managed window.
        windows: Vec<Window>,
    },
    /// A window was mapped, or one of its properties changed.
    WindowOpenedOrChanged {
        /// The window.
        window: Window,
    },
    /// A window is gone.
    WindowClosed {
        /// Its id.
        id: u64,
    },
    /// The keyboard focus moved.
    WindowFocusChanged {
        /// The newly focused window, or `None`.
        id: Option<u64>,
    },
    /// A window started or stopped floating.
    FloatingChanged {
        /// The window.
        id: u64,
        /// Whether it floats now.
        floating: bool,
    },
    /// A window changed fullscreen mode.
    FullscreenChanged {
        /// The window.
        id: u64,
        /// The new mode, or `None` when it is windowed again.
        fullscreen: Option<FullscreenMode>,
    },
    /// A workspace switched layouts, or a reload changed the current kind.
    LayoutChanged {
        /// Output name.
        output: Option<String>,
        /// 1-based workspace index, when the switch was per workspace.
        #[serde(default)]
        workspace_index: Option<usize>,
        /// The layout now in use.
        name: String,
        /// Interaction and fallback policy; absent on older compositors.
        #[serde(default)]
        kind: LayoutKind,
    },
    /// The full output state; the first output event of a stream.
    OutputsChanged {
        /// Every connected output.
        outputs: Vec<Output>,
    },
    /// An output was enabled.
    OutputAdded {
        /// The output.
        output: Output,
    },
    /// An output went away.
    OutputRemoved {
        /// Its name.
        name: String,
    },
    /// An output changed scale, mode or position.
    OutputChanged {
        /// The output.
        output: Output,
    },
    /// A configuration load finished, at startup or on `reload-config`.
    ConfigLoaded {
        /// Whether the file had errors (the previous configuration then stays
        /// in effect).
        failed: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_roundtrip() {
        let line = serde_json::to_string(&Request::Version).unwrap();
        assert_eq!(line, r#""Version""#);
        let reply: Reply = Ok(Response::Version("0.1.0".into()));
        let line = serde_json::to_string(&reply).unwrap();
        assert_eq!(line, r#"{"Ok":{"Version":"0.1.0"}}"#);
        let back: Reply = serde_json::from_str(&line).unwrap();
        assert_eq!(back, reply);
    }

    #[test]
    fn requests_roundtrip() {
        for request in [
            Request::Outputs,
            Request::Windows,
            Request::FocusedWindow,
            Request::FocusedOutput,
            Request::EventStream,
            Request::ReloadConfig,
            Request::XwaylandStatus,
            Request::Metrics,
            Request::Action(Action::FocusWorkspaceDown),
            Request::Action(Action::Spawn {
                command: vec!["foot".into()],
            }),
            Request::LayoutSwitch {
                output: Some("eDP-1".into()),
                name: "dwindle".into(),
            },
            Request::OutputConfig {
                output: "eDP-1".into(),
                action: OutputAction::Scale(1.5),
            },
            Request::OutputConfig {
                output: "eDP-1".into(),
                action: OutputAction::Mode {
                    width: 1920,
                    height: 1080,
                    refresh: Some(60_000),
                },
            },
            Request::OutputConfig {
                output: "DP-2".into(),
                action: OutputAction::Position { x: 1920, y: 0 },
            },
        ] {
            let line = serde_json::to_string(&request).unwrap();
            assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), request);
        }
    }

    #[test]
    fn xwayland_status_roundtrips() {
        let reply: Reply = Ok(Response::XwaylandStatus(XwaylandStatus {
            enabled: true,
            configured: true,
            display: Some(":0".into()),
            running: false,
            on_demand: true,
            satellite_path: "xwayland-satellite".into(),
        }));
        let line = serde_json::to_string(&reply).unwrap();
        assert_eq!(serde_json::from_str::<Reply>(&line).unwrap(), reply);

        // An older compositor knows neither the field nor the variant; a newer
        // one must not insist on the field either.
        let line = r#"{"enabled":false,"running":false,"on_demand":true,"satellite_path":"x"}"#;
        let status = serde_json::from_str::<XwaylandStatus>(line).unwrap();
        assert_eq!(status.display, None);
    }

    #[test]
    fn metrics_additions_are_optional_for_older_compositors() {
        let legacy = serde_json::json!({
            "outputs": {"eDP-1": {
                "frames_submitted": 5, "frames_no_damage": 1, "frames_skipped": 0,
                "frames_late": 2, "since_last_frame_us": 100, "last_render_us": 5,
                "mean_render_us": 4, "p95_render_us": 8, "last_sync_wait_us": 0,
                "worst_sync_wait_us": 0
            }},
            "capture": {"frames": 0, "unchanged": 0, "deferred": 0,
                "dmabuf_frames": 0, "failed": 0, "bytes_read_back": 0,
                "last_time_us": 0, "mean_time_us": 0},
            "loop_time": {"iterations": 4, "last_total_ns": 10, "last_update_ns": 2,
                "last_render_ns": 7, "last_flush_ns": 1, "worst_total_ns": 10,
                "worst_phase": "render"}
        });
        let metrics: Metrics = serde_json::from_value(legacy).unwrap();
        assert_eq!(metrics.outputs["eDP-1"].frames_late, 2);
        assert_eq!(
            metrics.outputs["eDP-1"].presentation,
            PresentationMetrics::default()
        );
        assert_eq!(metrics.outputs["eDP-1"].scene, TimingMetrics::default());
        assert_eq!(metrics.loop_time.total, TimingMetrics::default());
        assert_eq!(metrics.layout, LayoutMetrics::default());
        assert_eq!(metrics.ipc_requests, TimingMetrics::default());
        assert_eq!(metrics.uptime_ns, 0);
        return;
    }

    #[test]
    fn metrics_roundtrip_preserves_signed_errors_and_sequence_zero() {
        let mut metrics = Metrics {
            uptime_ns: 1_000,
            ..Default::default()
        };
        metrics.outputs.insert(
            "DP-1".into(),
            OutputMetrics {
                p99_render_us: 300,
                scene: TimingMetrics {
                    samples: 7,
                    total_ns: 100,
                    p99_ns: 30,
                    ..Default::default()
                },
                presentation: PresentationMetrics {
                    drm_presented: 7,
                    last_sequence: Some(0),
                    last_sequence_delta: Some(1),
                    last_prediction_error_ns: Some(-3),
                    ..Default::default()
                },
                gpu: TimingMetrics {
                    samples: 3,
                    total_ns: 90,
                    p99_ns: 40,
                    ..Default::default()
                },
                gpu_slow_frames: 2,
                ..Default::default()
            },
        );
        let reply: Reply = Ok(Response::Metrics(Box::new(metrics)));
        let line = serde_json::to_string(&reply).unwrap();
        assert_eq!(serde_json::from_str::<Reply>(&line).unwrap(), reply);
        assert_eq!(
            serde_json::from_str::<Request>(r#""Metrics""#).unwrap(),
            Request::Metrics
        );
        return;
    }

    #[test]
    fn events_roundtrip() {
        let workspace = Workspace {
            index: 1,
            output: Some("winit".into()),
            is_active: true,
            is_focused: true,
            active_window_id: Some(3),
            layout: "columns".into(),
            layout_kind: LayoutKind::Tiling,
        };
        let window = Window {
            id: 3,
            title: Some("foot".into()),
            app_id: Some("foot".into()),
            is_focused: true,
            is_floating: false,
            is_layout_managed: Some(true),
            is_minimized: false,
            is_maximized: false,
            fullscreen: None,
            output: Some("winit".into()),
            workspace: Some(1),
        };
        for event in [
            Event::WorkspacesChanged {
                workspaces: vec![workspace.clone()],
            },
            Event::WindowsChanged {
                windows: vec![window.clone()],
            },
            Event::WindowOpenedOrChanged {
                window: window.clone(),
            },
            Event::WindowFocusChanged { id: Some(3) },
            Event::FloatingChanged {
                id: 3,
                floating: true,
            },
            Event::FullscreenChanged {
                id: 3,
                fullscreen: Some(FullscreenMode::Windowed),
            },
            Event::LayoutChanged {
                output: Some("winit".into()),
                workspace_index: Some(1),
                name: "columns".into(),
                kind: LayoutKind::Tiling,
            },
            Event::ConfigLoaded { failed: false },
        ] {
            let line = serde_json::to_string(&event).unwrap();
            assert_eq!(serde_json::from_str::<Event>(&line).unwrap(), event);
        }
    }

    #[test]
    fn optional_fields_stay_omittable() {
        // An older compositor sends a window without the newer fields.
        let line = r#"{"id":1,"is_focused":false,"is_floating":true}"#;
        let window = serde_json::from_str::<Window>(line).unwrap();
        assert_eq!(window.title, None);
        assert_eq!(window.workspace, None);
        assert!(!window.is_minimized);
        assert!(!window.is_maximized);
        assert_eq!(window.is_layout_managed, None);
        let line = r#"{"WindowOpenedOrChanged":{"window":{"id":1,"is_focused":false,"is_floating":false}}}"#;
        assert!(serde_json::from_str::<Event>(line).is_ok());
    }

    #[test]
    fn layout_policy_fields_preserve_old_wire_defaults() {
        let workspace: Workspace = serde_json::from_str(
            r#"{"index":1,"is_active":true,"is_focused":true,"layout":"columns"}"#,
        )
        .unwrap();
        assert_eq!(workspace.layout_kind, LayoutKind::Tiling);
        let event: Event =
            serde_json::from_str(r#"{"LayoutChanged":{"name":"old-layout"}}"#).unwrap();
        assert_eq!(
            event,
            Event::LayoutChanged {
                output: None,
                workspace_index: None,
                name: "old-layout".into(),
                kind: LayoutKind::Tiling,
            }
        );
        for (floating, managed) in [(false, true), (true, true), (true, false)] {
            let mut window: Window =
                serde_json::from_str(r#"{"id":1,"is_focused":false,"is_floating":false}"#).unwrap();
            window.is_floating = floating;
            window.is_layout_managed = Some(managed);
            let json = serde_json::to_value(&window).unwrap();
            assert_eq!(json["is_layout_managed"], managed);
            assert_eq!(serde_json::from_value::<Window>(json).unwrap(), window);
        }
        for kind in [LayoutKind::Tiling, LayoutKind::Floating] {
            let event = Event::LayoutChanged {
                output: Some("headless".into()),
                workspace_index: Some(1),
                name: "custom".into(),
                kind,
            };
            let json = serde_json::to_value(&event).unwrap();
            assert_eq!(
                json["LayoutChanged"]["kind"],
                if kind == LayoutKind::Floating {
                    "floating"
                } else {
                    "tiling"
                }
            );
            assert_eq!(serde_json::from_value::<Event>(json).unwrap(), event);
        }
    }
}
