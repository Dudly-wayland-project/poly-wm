//! Hardware presentation accounting, separate from scheduling clock estimates.
//!
//! Only completed DRM frames with monotonic timestamps can form intervals.
//! Animation epochs distinguish a continuous animation from separate interactions
//! without hiding a long stall inside a still-running animation as idle time.

use std::time::Duration;

use super::IDLE_GAP;
use super::timing::{TimingStats, nanos};

/// Metadata attached only after a frame was successfully queued to KMS.
#[derive(Debug, Clone, Copy)]
pub struct FrameSample {
    /// Animation sampling target on CLOCK_MONOTONIC.
    pub target: Duration,
    /// Actual nominal mode interval, without the scheduler's clamps.
    pub interval: Option<Duration>,
    /// VRR state at submission, not at completion.
    pub vrr: bool,
    /// Compositor-wide animation epoch, absent outside layout/Toast animation.
    pub animation: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
struct PresentedFrame {
    time: Duration,
    sequence: u32,
    sample: FrameSample,
}

/// Per-output hardware history and independently counted synthetic boundaries.
#[derive(Debug, Default, Clone)]
pub struct PresentationStats {
    counters: poly_ipc::PresentationMetrics,
    pending: Option<FrameSample>,
    previous: Option<PresentedFrame>,
    fixed: TimingStats,
    variable: TimingStats,
    animation: TimingStats,
    prediction: TimingStats,
    vrr_prediction: TimingStats,
}

impl PresentationStats {
    /// Remember the sample of the single in-flight DRM frame.
    pub fn submitted(&mut self, sample: FrameSample) {
        self.pending = Some(sample);
        return;
    }

    /// End continuity after a session pause or loss of a reliable boundary.
    pub fn reset(&mut self) {
        self.pending = None;
        self.previous = None;
        self.counters.last_sequence_delta = None;
        return;
    }

    /// Record a completed DRM frame. Missing hardware metadata is counted but
    /// cannot contribute event-handler latency as if it were presentation time.
    pub fn presented(&mut self, hardware: Option<(Duration, u32)>) {
        let sample = self.pending.take();
        self.counters.last_sequence_delta = None;
        self.counters.last_target_ns = sample.map(|sample| return nanos(sample.target));
        self.counters.last_prediction_error_ns = None;
        self.counters.refresh_interval_ns =
            sample.and_then(|sample| return sample.interval.map(nanos));
        self.counters.vrr = sample.is_some_and(|sample| return sample.vrr);
        let Some((time, sequence)) = hardware.filter(|(time, _)| return !time.is_zero()) else {
            self.counters.drm_fallback += 1;
            self.counters.last_timestamp_ns = None;
            self.counters.last_sequence = None;
            self.previous = None;
            return;
        };
        self.counters.drm_presented += 1;
        self.counters.last_timestamp_ns = Some(nanos(time));
        self.counters.last_sequence = Some(sequence);
        let Some(sample) = sample else {
            self.previous = None;
            return;
        };
        let error = time.abs_diff(sample.target);
        let magnitude = i64::try_from(error.as_nanos()).unwrap_or(i64::MAX);
        self.counters.last_prediction_error_ns = Some(if time < sample.target {
            -magnitude
        } else {
            magnitude
        });
        if sample.vrr {
            self.vrr_prediction.record(error);
        } else {
            self.prediction.record(error);
        }
        let current = PresentedFrame {
            time,
            sequence,
            sample,
        };
        let previous = self.previous.replace(current);
        let Some(previous) = previous else {
            return;
        };
        // A mode/VRR change starts a different timing population.
        if previous.sample.interval != sample.interval || previous.sample.vrr != sample.vrr {
            return;
        }
        let delta = sequence.wrapping_sub(previous.sequence);
        if time <= previous.time || delta == 0 || delta > i32::MAX as u32 {
            self.counters.discontinuities += 1;
            return;
        }
        self.counters.last_sequence_delta = Some(delta);
        let gap = time - previous.time;
        if let Some(interval) = sample
            .interval
            .filter(|interval| return !sample.vrr && !interval.is_zero())
        {
            // Reject sequence resets/jumps that cannot describe this amount
            // of elapsed fixed-refresh time. Keep one slot of tolerance for
            // timestamp jitter and nominal-versus-actual mode rounding.
            if gap.abs_diff(interval.saturating_mul(delta)) > interval {
                self.counters.discontinuities += 1;
                self.counters.last_sequence_delta = None;
                return;
            }
        }
        let animating = sample.animation.is_some() && sample.animation == previous.sample.animation;
        if gap > IDLE_GAP && !animating {
            self.counters.idle_intervals += 1;
            return;
        }
        if sample.vrr {
            self.variable.record(gap);
            return;
        }
        self.fixed.record(gap);
        if animating {
            self.animation.record(gap);
            if let Some(interval) = sample
                .interval
                .filter(|interval| return !interval.is_zero())
            {
                // Require agreement between elapsed hardware time and sequence:
                // an unexpected sequence jump alone is not evidence of a miss.
                if gap > interval.mul_f64(1.5) && delta > 1 {
                    self.counters.animation_frames_late += 1;
                    self.counters.animation_missed_refreshes += u64::from(delta - 1);
                }
            }
        }
        return;
    }

    /// Count a timer boundary without adding it to actual presentation history.
    pub fn estimated_vblank(&mut self) {
        self.counters.estimated_vblanks += 1;
        self.reset();
        return;
    }

    /// Count a nested host redraw event, which has no hardware timestamp.
    pub fn nested_host_frame(&mut self) {
        self.counters.nested_host_frames += 1;
        return;
    }

    /// Count a synthetic headless frame.
    pub fn headless_frame(&mut self) {
        self.counters.headless_frames += 1;
        return;
    }

    /// Snapshot fixed/variable populations without mutating their histories.
    pub fn snapshot(&self) -> poly_ipc::PresentationMetrics {
        return poly_ipc::PresentationMetrics {
            fixed_intervals: self.fixed.snapshot(),
            vrr_intervals: self.variable.snapshot(),
            animation_intervals: self.animation.snapshot(),
            prediction_error: self.prediction.snapshot(),
            vrr_prediction_error: self.vrr_prediction.snapshot(),
            ..self.counters.clone()
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn present(
        stats: &mut PresentationStats,
        millis: u64,
        sequence: u32,
        animation: Option<u64>,
        vrr: bool,
    ) {
        stats.submitted(FrameSample {
            target: Duration::from_millis(millis + 2),
            interval: Some(Duration::from_millis(10)),
            vrr,
            animation,
        });
        stats.presented(Some((Duration::from_millis(millis), sequence)));
        return;
    }

    #[test]
    fn actual_timestamps_and_signed_prediction_error() {
        let mut stats = PresentationStats::default();
        present(&mut stats, 100, 10, Some(1), false);
        present(&mut stats, 110, 11, Some(1), false);
        present(&mut stats, 140, 14, Some(1), false);
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.last_timestamp_ns, Some(140_000_000));
        assert_eq!(snapshot.last_target_ns, Some(142_000_000));
        assert_eq!(snapshot.last_prediction_error_ns, Some(-2_000_000));
        assert_eq!(snapshot.prediction_error.p99_ns, 2_000_000);
        assert_eq!(snapshot.fixed_intervals.samples, 2);
        assert_eq!(snapshot.fixed_intervals.p99_ns, 30_000_000);
        assert_eq!(snapshot.animation_frames_late, 1);
        assert_eq!(snapshot.animation_missed_refreshes, 2);
        return;
    }

    #[test]
    fn idle_and_separate_animations_are_not_missed_refreshes() {
        let mut stats = PresentationStats::default();
        present(&mut stats, 100, 10, Some(1), false);
        present(&mut stats, 3_100, 310, Some(2), false);
        present(&mut stats, 3_200, 320, None, false);
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.idle_intervals, 1);
        assert_eq!(snapshot.animation_intervals.samples, 0);
        assert_eq!(snapshot.animation_missed_refreshes, 0);
        assert_eq!(snapshot.fixed_intervals.samples, 1);
        return;
    }

    #[test]
    fn a_long_stall_during_the_same_animation_is_not_hidden_as_idle() {
        let mut stats = PresentationStats::default();
        present(&mut stats, 100, 10, Some(1), false);
        present(&mut stats, 1_100, 110, Some(1), false);
        assert_eq!(stats.snapshot().idle_intervals, 0);
        assert_eq!(stats.snapshot().animation_missed_refreshes, 99);
        return;
    }

    #[test]
    fn vrr_is_a_separate_population_without_fixed_refresh_misses() {
        let mut stats = PresentationStats::default();
        present(&mut stats, 100, 10, Some(1), true);
        present(&mut stats, 140, 14, Some(1), true);
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.vrr_intervals.samples, 1);
        assert_eq!(snapshot.fixed_intervals.samples, 0);
        assert_eq!(snapshot.vrr_prediction_error.samples, 2);
        assert_eq!(snapshot.animation_missed_refreshes, 0);
        return;
    }

    #[test]
    fn sequence_wrap_is_valid_but_reset_or_duplicate_time_is_not() {
        let mut stats = PresentationStats::default();
        present(&mut stats, 100, u32::MAX, Some(1), false);
        present(&mut stats, 110, 0, Some(1), false);
        assert_eq!(stats.snapshot().last_sequence_delta, Some(1));
        present(&mut stats, 120, 0, Some(1), false);
        present(&mut stats, 120, 1, Some(1), false);
        present(&mut stats, 130, 0, Some(1), false);
        assert_eq!(stats.snapshot().discontinuities, 3);
        assert_eq!(stats.snapshot().fixed_intervals.samples, 1);
        return;
    }

    #[test]
    fn estimates_fallbacks_and_mode_changes_break_continuity() {
        let mut stats = PresentationStats::default();
        present(&mut stats, 100, 10, Some(1), false);
        stats.estimated_vblank();
        present(&mut stats, 140, 14, Some(1), false);
        stats.presented(None);
        present(&mut stats, 180, 18, Some(1), false);
        present(&mut stats, 220, 22, Some(1), true);
        stats.submitted(FrameSample {
            target: Duration::from_millis(230),
            interval: None,
            vrr: true,
            animation: Some(1),
        });
        stats.presented(Some((Duration::from_millis(230), 23)));
        stats.nested_host_frame();
        stats.headless_frame();
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.drm_fallback, 1);
        assert_eq!(snapshot.estimated_vblanks, 1);
        assert_eq!(snapshot.nested_host_frames, 1);
        assert_eq!(snapshot.headless_frames, 1);
        assert_eq!(snapshot.fixed_intervals.samples, 0);
        assert_eq!(snapshot.vrr_intervals.samples, 0);
        assert_eq!(snapshot.animation_missed_refreshes, 0);
        return;
    }

    #[test]
    fn an_impossible_sequence_jump_is_not_a_billion_missed_refreshes() {
        let mut stats = PresentationStats::default();
        present(&mut stats, 100, 10, Some(1), false);
        present(&mut stats, 120, 1_000_000, Some(1), false);
        assert_eq!(stats.snapshot().discontinuities, 1);
        assert_eq!(stats.snapshot().animation_missed_refreshes, 0);
        assert_eq!(stats.snapshot().last_sequence_delta, None);
        return;
    }

    #[test]
    fn missing_targets_and_unknown_refresh_cannot_create_missed_refreshes() {
        let mut stats = PresentationStats::default();
        stats.presented(Some((Duration::from_secs(1), 100)));
        assert_eq!(stats.snapshot().last_target_ns, None);
        assert_eq!(stats.snapshot().prediction_error.samples, 0);
        for (millis, sequence) in [(1_010, 101), (1_040, 104)] {
            stats.submitted(FrameSample {
                target: Duration::from_millis(millis - 1),
                interval: None,
                vrr: false,
                animation: Some(1),
            });
            stats.presented(Some((Duration::from_millis(millis), sequence)));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.last_prediction_error_ns, Some(1_000_000));
        assert_eq!(snapshot.refresh_interval_ns, None);
        assert_eq!(snapshot.fixed_intervals.samples, 1);
        assert_eq!(snapshot.animation_missed_refreshes, 0);
        return;
    }

    #[test]
    fn high_refresh_intervals_are_not_clamped_to_the_scheduler_range() {
        let mut stats = PresentationStats::default();
        for (millis, sequence) in [(100, 50), (104, 52)] {
            stats.submitted(FrameSample {
                target: Duration::from_millis(millis),
                interval: Some(Duration::from_millis(2)),
                vrr: false,
                animation: Some(1),
            });
            stats.presented(Some((Duration::from_millis(millis), sequence)));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.refresh_interval_ns, Some(2_000_000));
        assert_eq!(snapshot.animation_missed_refreshes, 1);
        return;
    }
}
