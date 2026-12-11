//! Frame and capture counters.
//!
//! Everything here answers "is it actually slow?", which is the question every
//! performance change should start from. The numbers are cheap to keep (a few
//! adds per frame) and are exposed over IPC so a change can be measured on a
//! running compositor instead of argued about.
//!
//! Totals and bounded histories advance only when work actually happens, never
//! from a sampling timer. Rates come from the difference between two snapshots;
//! percentiles are calculated on request, not on the hot recording path.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use smithay::output::Output;

use crate::backend::RenderResult;

pub mod presentation;
mod timing;

use presentation::PresentationStats;
pub use timing::TimingStats;

/// How many frame intervals of history the frame-time percentiles keep.
///
/// A power of two so the ring is a mask instead of a modulo. At 60 Hz this is
/// about two seconds, long enough to include a slow animation and short enough
/// that an old hitch stops skewing the numbers.
const FRAME_HISTORY: usize = 128;

/// A gap longer than this is an idle period, not a dropped frame.
///
/// Used by the legacy submission estimate and by presentation intervals outside
/// a continuous animation. New animation metrics retain stalls longer than this
/// when both submissions belong to the same animation epoch.
const IDLE_GAP: Duration = Duration::from_millis(500);

/// Per-output frame statistics.
#[derive(Debug, Clone)]
pub struct OutputMetrics {
    /// Frames handed to the display.
    pub frames_submitted: u64,
    /// Rendered frames that had no damage and were not presented.
    pub frames_no_damage: u64,
    /// Renders that did not produce a frame (a paused session, a lost device).
    pub frames_skipped: u64,
    /// Legacy submission-gap estimate; not actual presentation lateness.
    pub frames_late: u64,
    /// When the last frame was submitted, for a live "how long ago" reading.
    ///
    /// Stored as the instant rather than a running total: a total only advances
    /// when something happens to update it, so an idle output would report a
    /// gap that stopped growing. A reader subtracting from `now` always gets the
    /// truth.
    pub last_frame_at: Option<Instant>,
    /// Duration of the most recent render call, from the event loop's point of
    /// view: element building, drawing and queueing the frame.
    pub last_render: Duration,
    /// Running total of [`Self::last_render`], for an average.
    pub total_render: Duration,
    /// Time spent blocked waiting for the GPU to finish the frame.
    ///
    /// Separate from the render time on purpose: on hardware that cannot export
    /// a fence, the compositor has to wait for completion before queueing the
    /// frame, and that wait is where a weak GPU's cost actually shows up. It is
    /// zero on hardware that can hand the fence to KMS.
    pub last_sync_wait: Duration,
    /// Slowest frame completion wait seen since startup.
    pub worst_sync_wait: Duration,
    /// All backend render attempts, including skipped and no-damage calls.
    pub render: TimingStats,
    /// Display element construction.
    pub scene: TimingStats,
    /// CPU time issuing rendering/damage operations, not GPU execution time.
    pub draw: TimingStats,
    /// Queue/submit attempts, including failures.
    pub submit: TimingStats,
    /// Explicit blocking GPU waits.
    pub sync_wait: TimingStats,
    /// GPU execution time per frame, from the fence that KMS was handed.
    ///
    /// [`Self::draw`] stops when the command stream is queued; the GPU may
    /// still be working for several more milliseconds, and on a weak GPU that
    /// is where a composited 1080p frame actually misses the refresh. This is
    /// measured by polling the frame's [`smithay::backend::renderer::sync::SyncPoint`]
    /// without ever blocking the event loop.
    pub gpu: TimingStats,
    /// Frames whose GPU fence had still not signalled when it was next polled,
    /// i.e. the GPU had not finished the frame before the next one was due.
    pub gpu_slow_frames: u64,
    /// A frame handed to KMS whose GPU completion has not been observed yet.
    pub gpu_in_flight: Option<GpuSample>,
    /// Actual hardware timestamps and separate synthetic boundary counters.
    pub presentation: PresentationStats,
    /// Most recent frame durations, for percentiles.
    recent: [Duration; FRAME_HISTORY],
    /// Write index into [`Self::recent`].
    recent_len: usize,
}

/// One submitted frame's GPU fence, kept only to measure completion time.
#[derive(Clone)]
pub struct GpuSample {
    /// When the frame was handed to KMS.
    pub submitted_at: Instant,
    /// The fence KMS will wait on before presenting the frame.
    pub sync: smithay::backend::renderer::sync::SyncPoint,
}

impl std::fmt::Debug for GpuSample {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        return f
            .debug_struct("GpuSample")
            .field("submitted_at", &self.submitted_at)
            .finish_non_exhaustive();
    }
}

impl Default for OutputMetrics {
    fn default() -> Self {
        return Self {
            frames_submitted: 0,
            frames_no_damage: 0,
            frames_skipped: 0,
            frames_late: 0,
            last_frame_at: None,
            last_render: Duration::ZERO,
            total_render: Duration::ZERO,
            last_sync_wait: Duration::ZERO,
            worst_sync_wait: Duration::ZERO,
            render: TimingStats::default(),
            scene: TimingStats::default(),
            draw: TimingStats::default(),
            submit: TimingStats::default(),
            sync_wait: TimingStats::default(),
            gpu: TimingStats::default(),
            gpu_slow_frames: 0,
            gpu_in_flight: None,
            presentation: PresentationStats::default(),
            recent: [Duration::ZERO; FRAME_HISTORY],
            recent_len: 0,
        };
    }
}

impl OutputMetrics {
    /// Record one render call.
    pub fn record(
        &mut self,
        result: RenderResult,
        render_time: Duration,
        now: Instant,
        frame_interval: Duration,
    ) {
        self.last_render = render_time;
        self.total_render += render_time;
        self.render.record(render_time);
        match result {
            RenderResult::Submitted => {
                // Preserve the legacy submission-gap estimate. Submission time
                // alone cannot establish whether a VBlank was actually missed.
                //
                // An idle period is not stutter. This compositor only renders
                // when something changed, so coming back from two seconds of
                // nothing is a gap of two seconds and would be counted here on
                // every single interaction — which is how a healthy compositor
                // ends up reporting a quarter of its frames as late. A gap longer
                // than [`IDLE_GAP`] is a period with no frames to drop, so it is
                // not counted at all.
                let gap = self
                    .last_frame_at
                    .map(|last| return now.saturating_duration_since(last))
                    .filter(|gap| return *gap <= IDLE_GAP);
                if gap.is_some_and(|gap| return gap > frame_interval.mul_f64(1.5)) {
                    self.frames_late += 1;
                }
                self.frames_submitted += 1;
                self.last_frame_at = Some(now);
                self.recent[self.recent_len % FRAME_HISTORY] = render_time;
                self.recent_len = self.recent_len.wrapping_add(1);
            }
            RenderResult::NoDamage => self.frames_no_damage += 1,
            RenderResult::Skipped => self.frames_skipped += 1,
        }
    }

    /// Record how long one frame waited for the GPU to finish.
    pub fn record_sync_wait(&mut self, waited: Duration) {
        self.last_sync_wait = waited;
        self.sync_wait.record(waited);
        if waited > self.worst_sync_wait {
            self.worst_sync_wait = waited;
        }
        return;
    }

    /// Remember the fence of a frame just handed to KMS, replacing any pending one.
    ///
    /// The replaced sample is recorded as never having been polled to
    /// completion: a new frame was submitted before the previous GPU fence was
    /// observed, which is exactly the "GPU behind KMS" case this measures.
    pub fn record_gpu_submitted(
        &mut self,
        submitted_at: Instant,
        sync: smithay::backend::renderer::sync::SyncPoint,
    ) {
        if self.gpu_in_flight.take().is_some() {
            self.gpu_slow_frames += 1;
        }
        self.gpu_in_flight = Some(GpuSample { submitted_at, sync });
        return;
    }

    /// Poll the in-flight fence without blocking and record its completion.
    ///
    /// Called once per render attempt and at each VBlank, so a frame the GPU
    /// finished in the meantime lands in the history; a fence that is still
    /// unsignalled simply stays in flight.
    pub fn poll_gpu(&mut self) {
        let Some(sample) = &self.gpu_in_flight else {
            return;
        };
        if !sample.sync.is_reached() {
            return;
        }
        let elapsed = Instant::now().saturating_duration_since(sample.submitted_at);
        self.gpu.record(elapsed);
        self.gpu_in_flight = None;
        return;
    }

    /// How long ago the last frame was submitted.
    pub fn since_last_frame(&self, now: Instant) -> Duration {
        return match self.last_frame_at {
            Some(last) => now.saturating_duration_since(last),
            None => Duration::ZERO,
        };
    }

    /// The mean render time of the recorded frames.
    pub fn mean_render(&self) -> Duration {
        let frames = self.recent_len.min(FRAME_HISTORY);
        if frames == 0 {
            return Duration::ZERO;
        }
        let total: Duration = self.recent[..frames].iter().sum();
        return total / u32::try_from(frames).unwrap_or(1);
    }

    /// A frame-time percentile, `0.0..=1.0`, from the recent history.
    ///
    /// The 95th percentile is the useful one: it is where a hitch shows up even
    /// when the mean looks healthy.
    pub fn percentile(&self, fraction: f64) -> Duration {
        let frames = self.recent_len.min(FRAME_HISTORY);
        if frames == 0 {
            return Duration::ZERO;
        }
        let mut sorted = self.recent;
        sorted[..frames].sort_unstable();
        return timing::percentile(&sorted[..frames], fraction);
    }
}

/// Capture statistics, accumulated across every session.
#[derive(Debug, Default, Clone)]
pub struct CaptureMetrics {
    /// Frames rendered into a client's buffer.
    pub frames: u64,
    /// Frames that found nothing to change and copied nothing.
    pub unchanged: u64,
    /// Frames whose readback was deferred to a later iteration because the GPU
    /// had not finished.
    pub deferred: u64,
    /// Frames drawn straight into a client's DMA-BUF.
    pub dmabuf_frames: u64,
    /// Frames that could not be produced at all (an error, not a client issue
    /// the protocol reports).
    pub failed: u64,
    /// Bytes copied out of the framebuffer, over the process lifetime.
    pub bytes_read_back: u64,
    /// Running total of the capture cost, for an average.
    pub total_time: Duration,
    /// Duration of the most recent capture.
    pub last_time: Duration,
    /// Work after scene construction, including failed capture calls.
    pub work: TimingStats,
    /// Scene construction or capture-element cache lookup.
    pub scene: TimingStats,
    /// Deferred readback attempts, including readiness polls.
    pub readback: TimingStats,
    /// Queue-to-success latency for completed deferred frames.
    pub deferred_latency: TimingStats,
    /// Successfully landed deferred frames.
    pub readback_completed: u64,
    /// Failed deferred readback attempts.
    pub readback_failed: u64,
}

impl CaptureMetrics {
    /// Record one capture frame.
    ///
    /// `None` counts a frame that produced no outcome at all.
    pub fn record(
        &mut self,
        outcome: Option<&crate::core::capture::CaptureOutcome>,
        elapsed: Duration,
        bytes: u64,
    ) {
        use crate::core::capture::CaptureOutcome;
        self.frames += 1;
        self.total_time += elapsed;
        self.last_time = elapsed;
        self.work.record(elapsed);
        self.bytes_read_back += bytes;
        match outcome {
            None => self.failed += 1,
            Some(CaptureOutcome::Unchanged) => self.unchanged += 1,
            Some(CaptureOutcome::Deferred) => self.deferred += 1,
            Some(CaptureOutcome::Dmabuf(_)) => self.dmabuf_frames += 1,
            Some(CaptureOutcome::Full(_) | CaptureOutcome::Damage(_)) => (),
        }
    }

    /// Record a deferred readback poll separately from its original frame.
    /// Successful completions account bytes once without counting another frame.
    pub fn record_readback(
        &mut self,
        outcome: &anyhow::Result<Option<crate::core::capture::CaptureOutcome>>,
        elapsed: Duration,
        latency: Duration,
    ) {
        self.readback.record(elapsed);
        match outcome {
            Ok(Some(outcome)) => {
                self.readback_completed += 1;
                self.bytes_read_back += outcome.readback_bytes();
                self.deferred_latency.record(latency);
            }
            Err(_) => self.readback_failed += 1,
            Ok(None) => (),
        }
        return;
    }
}

/// Where the event loop spends its time.
///
/// Without this the only visible number is the render call, which says nothing
/// about a frame that took 100 ms to even reach it. These probes cover the entire
/// post-dispatch callback, excluding event-source handlers and calloop sleep.
#[derive(Debug, Default, Clone)]
pub struct LoopMetrics {
    /// Iterations of the event loop callback.
    pub iterations: u64,
    /// Most recent total iteration time.
    pub last_total: Duration,
    /// Most recent cost of updating client state (`space.refresh`, layout tick,
    /// popup cleanup).
    pub last_update: Duration,
    /// Most recent cost of building and drawing the queued frames.
    pub last_render: Duration,
    /// Most recent cost of flushing client connections.
    pub last_flush: Duration,
    /// The slowest iteration seen since the counters started, and what it was.
    pub worst_total: Duration,
    /// Which phase dominated that worst iteration.
    pub worst_phase: &'static str,
    /// Complete post-dispatch callback, excluding dispatch and sleep.
    pub total: TimingStats,
    /// Work before client refresh, including capture and IPC below.
    pub maintenance: TimingStats,
    /// Capture-session refresh and deferred readback in maintenance.
    pub capture: TimingStats,
    /// IPC event-stream construction and diff in maintenance.
    pub ipc: TimingStats,
    /// Client refresh and layout tick.
    pub update: TimingStats,
    /// Rendering queued outputs.
    pub render: TimingStats,
    /// Flushing Wayland clients.
    pub flush: TimingStats,
}

/// Non-overlapping outer phases and nested maintenance probes for one callback.
#[derive(Debug, Default)]
pub struct LoopTimings {
    /// Entire post-dispatch callback.
    pub total: Duration,
    /// Client-state refresh.
    pub update: Duration,
    /// Backend rendering.
    pub render: Duration,
    /// Wayland client flush.
    pub flush: Duration,
    /// Maintenance before refresh; contains `capture` and `ipc`.
    pub maintenance: Duration,
    /// Capture-session maintenance.
    pub capture: Duration,
    /// IPC event-stream maintenance.
    pub ipc: Duration,
}

impl LoopMetrics {
    /// Record one iteration.
    pub fn record(&mut self, times: LoopTimings) {
        let LoopTimings {
            total,
            update,
            render,
            flush,
            maintenance,
            capture,
            ipc,
        } = times;
        self.iterations += 1;
        self.last_total = total;
        self.last_update = update;
        self.last_render = render;
        self.last_flush = flush;
        self.total.record(total);
        self.maintenance.record(maintenance);
        self.capture.record(capture);
        self.ipc.record(ipc);
        self.update.record(update);
        self.render.record(render);
        self.flush.record(flush);
        if total > self.worst_total {
            self.worst_total = total;
            self.worst_phase = [
                ("maintenance", maintenance),
                ("update", update),
                ("render", render),
                ("flush", flush),
            ]
            .into_iter()
            .max_by_key(|(_, elapsed)| return *elapsed)
            .map(|(phase, _)| return phase)
            .unwrap_or("");
        }
        return;
    }
}

/// Every output's frame counters.
#[derive(Debug, Default)]
pub struct Metrics {
    outputs: HashMap<Output, OutputMetrics>,
    /// Capture counters, across all sessions.
    pub capture: CaptureMetrics,
    /// Event loop phase timing.
    pub loop_time: LoopMetrics,
    /// Full relayout calls, including calls from event handlers.
    pub layout_relayout: TimingStats,
    /// Per-iteration layout tick (may contain relayout).
    pub layout_tick: TimingStats,
    /// IPC request processing/serialization during event-source dispatch.
    pub ipc_requests: TimingStats,
    /// Incremented when layout/Toast animation starts, so idle gaps between
    /// separate animations cannot be mistaken for continuous-animation misses.
    pub animation_epoch: u64,
}

impl Metrics {
    /// The counters of `output`, created on first use.
    pub fn output(&mut self, output: &Output) -> &mut OutputMetrics {
        return self.outputs.entry(output.clone()).or_default();
    }

    /// Forget an output that went away.
    ///
    /// Its counters are gone with it: a hotplug loop would otherwise grow the
    /// map without bound, and the totals of an output that no longer exists are
    /// not something anyone asked for.
    pub fn remove_output(&mut self, output: &Output) {
        self.outputs.remove(output);
        return;
    }

    /// Every output's counters, for reporting.
    ///
    /// An iterator rather than the map itself: `Output` has interior mutability,
    /// so handing out `&HashMap<Output, _>` would expose a mutable key type to
    /// the caller, and callers only ever want to read the pairs anyway.
    pub fn outputs(&self) -> impl Iterator<Item = (&Output, &OutputMetrics)> {
        return self.outputs.iter();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interval() -> Duration {
        return Duration::from_micros(16_667);
    }

    #[test]
    fn a_replaced_gpu_sample_marks_the_previous_frame_as_slow() {
        use smithay::backend::renderer::sync::SyncPoint;

        let now = Instant::now();
        let mut metrics = OutputMetrics::default();
        // A frame whose fence is already signalled is picked up by the next
        // poll and lands in the history.
        metrics.record_gpu_submitted(now, SyncPoint::signaled());
        metrics.poll_gpu();
        assert_eq!(metrics.gpu.snapshot().samples, 1);
        assert_eq!(metrics.gpu_slow_frames, 0);
        assert!(metrics.gpu_in_flight.is_none());

        // Submitting again before polling means the previous fence was never
        // observed to finish: the GPU was still busy when the next frame went
        // out, which is exactly the slow-GPU case.
        metrics.record_gpu_submitted(now, SyncPoint::signaled());
        metrics.record_gpu_submitted(now, SyncPoint::signaled());
        assert_eq!(metrics.gpu_slow_frames, 1);
        return;
    }

    #[test]
    fn coming_back_from_idle_is_not_a_dropped_frame() {
        // The compositor renders on demand, so an untouched desktop produces no
        // frames. The first frame after a pause has a gap of seconds, and
        // counting it as late made a healthy session report a quarter of its
        // frames as dropped.
        let start = Instant::now();
        let mut metrics = OutputMetrics::default();
        metrics.record(
            RenderResult::Submitted,
            Duration::from_micros(500),
            start,
            interval(),
        );
        metrics.record(
            RenderResult::Submitted,
            Duration::from_micros(500),
            start + Duration::from_secs(3),
            interval(),
        );
        assert_eq!(metrics.frames_submitted, 2);
        assert_eq!(
            metrics.frames_late, 0,
            "three seconds of nothing is an idle period, not a missed VBlank"
        );
    }

    #[test]
    fn a_stall_inside_the_idle_window_is_still_late() {
        // The other side of the same rule: a genuine stall short enough to be a
        // stall rather than a pause must still be counted.
        let start = Instant::now();
        let mut metrics = OutputMetrics::default();
        metrics.record(
            RenderResult::Submitted,
            Duration::from_micros(500),
            start,
            interval(),
        );
        metrics.record(
            RenderResult::Submitted,
            Duration::from_micros(500),
            start + IDLE_GAP - Duration::from_millis(1),
            interval(),
        );
        assert_eq!(metrics.frames_late, 1);
    }

    #[test]
    fn a_frame_arriving_after_more_than_a_slot_is_late() {
        let start = Instant::now();
        let mut metrics = OutputMetrics::default();
        metrics.record(
            RenderResult::Submitted,
            Duration::from_millis(2),
            start,
            interval(),
        );
        assert_eq!(metrics.frames_submitted, 1);
        assert_eq!(metrics.frames_late, 0, "the first frame has no predecessor");

        // One slot later: on time.
        metrics.record(
            RenderResult::Submitted,
            Duration::from_millis(2),
            start + Duration::from_millis(16),
            interval(),
        );
        assert_eq!(metrics.frames_late, 0);

        // Nearly two slots: the frame missed its VBlank.
        metrics.record(
            RenderResult::Submitted,
            Duration::from_millis(2),
            start + Duration::from_millis(46),
            interval(),
        );
        assert_eq!(metrics.frames_late, 1);
        // The gap is measured from the last submitted frame, whenever asked.
        assert_eq!(
            metrics.since_last_frame(start + Duration::from_millis(100)),
            Duration::from_millis(54)
        );
    }

    #[test]
    fn outcomes_are_counted_separately() {
        let mut metrics = OutputMetrics::default();
        metrics.record(
            RenderResult::Submitted,
            Duration::ZERO,
            Instant::now(),
            interval(),
        );
        metrics.record(
            RenderResult::NoDamage,
            Duration::ZERO,
            Instant::now(),
            interval(),
        );
        metrics.record(
            RenderResult::Skipped,
            Duration::ZERO,
            Instant::now(),
            interval(),
        );
        assert_eq!(metrics.frames_submitted, 1);
        assert_eq!(metrics.frames_no_damage, 1);
        assert_eq!(metrics.frames_skipped, 1);
    }

    #[test]
    fn percentiles_need_no_frames_to_report_zero() {
        let metrics = OutputMetrics::default();
        assert_eq!(metrics.mean_render(), Duration::ZERO);
        assert_eq!(metrics.percentile(0.95), Duration::ZERO);
    }

    #[test]
    fn the_p95_is_the_slow_frames_not_the_mean() {
        let mut metrics = OutputMetrics::default();
        // Ninety cheap frames and ten slow ones. The mean stays low, the 95th
        // percentile does not: that is the whole reason to look at it.
        for _ in 0..90 {
            metrics.record(
                RenderResult::Submitted,
                Duration::from_micros(500),
                Instant::now(),
                interval(),
            );
        }
        for _ in 0..10 {
            metrics.record(
                RenderResult::Submitted,
                Duration::from_millis(40),
                Instant::now(),
                interval(),
            );
        }
        assert!(metrics.mean_render() < Duration::from_millis(5));
        assert!(metrics.percentile(0.95) >= Duration::from_millis(40));
    }

    #[test]
    fn capture_counters_follow_the_outcome() {
        use crate::core::capture::CaptureOutcome;
        use smithay::utils::{Buffer, Size};

        let mut metrics = CaptureMetrics::default();
        metrics.record(
            Some(&CaptureOutcome::Full(Size::<i32, Buffer>::from((
                1920, 1080,
            )))),
            Duration::from_millis(3),
            1920 * 1080 * 4,
        );
        metrics.record(Some(&CaptureOutcome::Unchanged), Duration::ZERO, 0);
        metrics.record(Some(&CaptureOutcome::Deferred), Duration::ZERO, 0);
        metrics.record(
            Some(&CaptureOutcome::Dmabuf(Size::<i32, Buffer>::from((
                1920, 1080,
            )))),
            Duration::ZERO,
            0,
        );
        // A frame that produced no outcome at all is not an unchanged frame:
        // counting it as one would make a broken capture look healthy.
        metrics.record(None, Duration::ZERO, 0);
        assert_eq!(metrics.frames, 5);
        assert_eq!(metrics.unchanged, 1);
        assert_eq!(metrics.deferred, 1);
        assert_eq!(metrics.dmabuf_frames, 1);
        assert_eq!(metrics.failed, 1);
        assert_eq!(metrics.bytes_read_back, 1920 * 1080 * 4);
    }

    #[test]
    fn deferred_capture_polls_do_not_duplicate_frames_or_bytes() {
        use crate::core::capture::CaptureOutcome;
        use smithay::utils::{Buffer, Size};
        let mut metrics = CaptureMetrics::default();
        let cost = Duration::from_micros(20);
        metrics.record(Some(&CaptureOutcome::Deferred), cost, 0);
        metrics.record_readback(&Ok(None), cost, Duration::from_millis(1));
        assert_eq!(metrics.bytes_read_back, 0);
        metrics.record_readback(
            &Ok(Some(CaptureOutcome::Full(Size::<i32, Buffer>::from((
                10, 20,
            ))))),
            cost,
            Duration::from_millis(2),
        );
        metrics.record_readback(
            &Err(anyhow::anyhow!("readback failed")),
            cost,
            Duration::from_millis(3),
        );
        assert_eq!(metrics.frames, 1);
        assert_eq!(metrics.deferred, 1);
        assert_eq!(metrics.bytes_read_back, 800);
        assert_eq!(metrics.readback_completed, 1);
        assert_eq!(metrics.readback_failed, 1);
        assert_eq!(metrics.readback.snapshot().samples, 3);
        assert_eq!(metrics.deferred_latency.snapshot().samples, 1);
        assert_eq!(metrics.deferred_latency.snapshot().last_ns, 2_000_000);
        return;
    }

    #[test]
    fn capture_byte_accounting_distinguishes_shm_damage_and_dmabuf() {
        use crate::core::capture::CaptureOutcome;
        use smithay::utils::{Buffer, Rectangle, Size};
        let size = Size::<i32, Buffer>::from((10, 20));
        assert_eq!(CaptureOutcome::Full(size).readback_bytes(), 800);
        assert_eq!(CaptureOutcome::Dmabuf(size).readback_bytes(), 0);
        assert_eq!(CaptureOutcome::Unchanged.readback_bytes(), 0);
        assert_eq!(CaptureOutcome::Deferred.readback_bytes(), 0);
        let regions = vec![
            Rectangle::new((0, 0).into(), (2, 3).into()),
            Rectangle::new((5, 5).into(), (4, 5).into()),
        ];
        assert_eq!(CaptureOutcome::Damage(regions).readback_bytes(), 104);
        return;
    }

    #[test]
    fn loop_maintenance_is_visible_without_double_counting_nested_probes() {
        let mut metrics = LoopMetrics::default();
        metrics.record(LoopTimings {
            total: Duration::from_millis(12),
            maintenance: Duration::from_millis(9),
            capture: Duration::from_millis(6),
            ipc: Duration::from_millis(2),
            update: Duration::from_millis(1),
            render: Duration::from_millis(1),
            flush: Duration::from_millis(1),
        });
        metrics.record(LoopTimings {
            total: Duration::from_millis(2),
            render: Duration::from_millis(1),
            ..Default::default()
        });
        assert_eq!(metrics.iterations, 2);
        assert_eq!(metrics.last_total, Duration::from_millis(2));
        assert_eq!(metrics.worst_total, Duration::from_millis(12));
        assert_eq!(metrics.worst_phase, "maintenance");
        assert_eq!(metrics.total.snapshot().total_ns, 14_000_000);
        assert_eq!(metrics.capture.snapshot().total_ns, 6_000_000);
        return;
    }
}
