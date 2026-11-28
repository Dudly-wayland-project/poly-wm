//! Fixed-size histories: recording never allocates, sorting happens on request.

use std::time::Duration;

use super::FRAME_HISTORY;

/// Lifetime totals and the latest bounded set of duration samples.
#[derive(Debug, Clone)]
pub struct TimingStats {
    samples: u64,
    total: Duration,
    last: Duration,
    max: Duration,
    recent: [Duration; FRAME_HISTORY],
    len: usize,
    next: usize,
}

impl Default for TimingStats {
    fn default() -> Self {
        return Self {
            samples: 0,
            total: Duration::ZERO,
            last: Duration::ZERO,
            max: Duration::ZERO,
            recent: [Duration::ZERO; FRAME_HISTORY],
            len: 0,
            next: 0,
        };
    }
}

impl TimingStats {
    /// Record a call, including calls taking zero time at clock resolution.
    pub fn record(&mut self, elapsed: Duration) {
        self.samples = self.samples.saturating_add(1);
        self.total = self.total.saturating_add(elapsed);
        self.last = elapsed;
        self.max = self.max.max(elapsed);
        self.recent[self.next] = elapsed;
        self.next = (self.next + 1) % FRAME_HISTORY;
        self.len = (self.len + 1).min(FRAME_HISTORY);
        return;
    }

    /// Summarize without allocating or sorting on the recording path.
    pub fn snapshot(&self) -> poly_ipc::TimingMetrics {
        let mut sorted = self.recent;
        sorted[..self.len].sort_unstable();
        let mean = if self.len == 0 {
            Duration::ZERO
        } else {
            sorted[..self.len]
                .iter()
                .copied()
                .fold(Duration::ZERO, Duration::saturating_add)
                / self.len as u32
        };
        return poly_ipc::TimingMetrics {
            samples: self.samples,
            total_ns: nanos(self.total),
            last_ns: nanos(self.last),
            max_ns: nanos(self.max),
            mean_ns: nanos(mean),
            p95_ns: nanos(percentile(&sorted[..self.len], 0.95)),
            p99_ns: nanos(percentile(&sorted[..self.len], 0.99)),
        };
    }
}

/// Rounded percentile rank, matching the existing render percentile convention.
pub(super) fn percentile(sorted: &[Duration], fraction: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let index = ((sorted.len() - 1) as f64 * fraction.clamp(0.0, 1.0)).round() as usize;
    return sorted[index.min(sorted.len() - 1)];
}

/// Saturating duration conversion for the wire format.
pub(super) fn nanos(duration: Duration) -> u64 {
    return u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_single_sample() {
        let mut stats = TimingStats::default();
        assert_eq!(stats.snapshot(), poly_ipc::TimingMetrics::default());
        stats.record(Duration::from_nanos(7));
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.samples, 1);
        assert_eq!(snapshot.mean_ns, 7);
        assert_eq!(snapshot.p99_ns, 7);
        return;
    }

    #[test]
    fn history_wraps_but_totals_do_not() {
        let mut stats = TimingStats::default();
        stats.record(Duration::from_secs(1));
        for _ in 0..FRAME_HISTORY * 3 {
            stats.record(Duration::from_nanos(5));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.samples, 385);
        assert_eq!(snapshot.total_ns, 1_000_001_920);
        assert_eq!(snapshot.max_ns, 1_000_000_000);
        assert_eq!(snapshot.p95_ns, 5);
        assert_eq!(snapshot.p99_ns, 5);
        return;
    }

    #[test]
    fn percentiles_keep_the_tail_and_wire_values_saturate() {
        let mut stats = TimingStats::default();
        for value in 1..=100 {
            stats.record(Duration::from_nanos(value));
        }
        assert_eq!(stats.snapshot().p95_ns, 95);
        assert_eq!(stats.snapshot().p99_ns, 99);
        stats.record(Duration::MAX);
        assert_eq!(stats.snapshot().total_ns, u64::MAX);
        assert_eq!(stats.snapshot().max_ns, u64::MAX);
        return;
    }
}
