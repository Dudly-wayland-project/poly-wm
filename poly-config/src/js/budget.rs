//! A wall-clock budget for script execution.
//!
//! QuickJS calls the runtime's interrupt handler periodically while it runs.
//! Returning `true` from it aborts the running script. That is how an
//! accidental infinite loop in a configuration or layout is stopped without
//! hanging the compositor (`AGENTS.md` §2.7).
//!
//! A guard covers every operation that can invoke JavaScript, including object
//! accessors and exception formatting. Nested calls can shorten the deadline,
//! but cannot extend the enclosing configuration load's budget.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Nanoseconds value meaning "no deadline"; armed budgets are far below it.
const DISARMED: u64 = u64::MAX;

/// A deadline measured from a fixed origin.
///
/// `origin` never changes, so the deadline can live in an atomic and the
/// interrupt handler only needs shared access. The handler may be required to
/// be `Send` when rquickjs is built with its `parallel` feature, which is why
/// this is shared through an [`Arc`] rather than an `Rc`.
#[derive(Debug)]
pub(crate) struct Budget {
    origin: Instant,
    /// Deadline as nanoseconds since `origin`, or [`DISARMED`].
    deadline: AtomicU64,
}

/// Restore the enclosing deadline when a script boundary exits, including on
/// early error returns. The compositor uses guards in lexical, nested scopes.
#[must_use]
pub(crate) struct BudgetGuard<'a> {
    budget: &'a Budget,
    previous: u64,
}

impl Drop for BudgetGuard<'_> {
    fn drop(&mut self) {
        self.budget.deadline.store(self.previous, Ordering::Relaxed);
    }
}

impl Budget {
    /// A budget that starts disarmed.
    pub fn new() -> Self {
        return Self {
            origin: Instant::now(),
            deadline: AtomicU64::new(DISARMED),
        };
    }

    /// Enforce `limit` from now, or the enclosing deadline if it comes first.
    pub fn enter(&self, limit: Duration) -> BudgetGuard<'_> {
        let now = self.now_nanos();
        let deadline = now
            .saturating_add(limit.as_nanos().min(u128::from(DISARMED - 1)) as u64)
            .min(DISARMED - 1);
        // Only the compositor thread mutates deadlines. The interrupt handler
        // reads this scalar without publishing any other memory through it.
        let previous = self.deadline.load(Ordering::Relaxed);
        self.deadline
            .store(deadline.min(previous), Ordering::Relaxed);
        return BudgetGuard {
            budget: self,
            previous,
        };
    }

    /// Whether the armed window has run out.
    pub fn expired(&self) -> bool {
        let deadline = self.deadline.load(Ordering::Relaxed);
        if deadline == DISARMED {
            return false;
        }
        return self.now_nanos() >= deadline;
    }

    fn now_nanos(&self) -> u64 {
        let elapsed = self.origin.elapsed().as_nanos();
        return elapsed.min(u128::from(u64::MAX - 1)) as u64;
    }

    /// The QuickJS interrupt handler for this budget.
    pub fn handler(self: &Arc<Self>) -> impl FnMut() -> bool + 'static {
        let budget = self.clone();
        return move || return budget.expired();
    }
}

impl Default for Budget {
    fn default() -> Self {
        return Self::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disarmed_budget_never_expires() {
        let budget = Budget::new();
        assert!(!budget.expired());
        let guard = budget.enter(Duration::ZERO);
        assert!(budget.expired());
        drop(guard);
        assert!(!budget.expired());
    }

    #[test]
    fn an_armed_budget_expires_after_its_window() {
        let budget = Budget::new();
        let _guard = budget.enter(Duration::ZERO);
        assert!(budget.expired());
    }

    #[test]
    fn the_handler_reports_expiry() {
        let budget = Arc::new(Budget::new());
        let mut handler = budget.handler();
        assert!(!handler());
        let _guard = budget.enter(Duration::ZERO);
        assert!(handler());
    }

    #[test]
    fn a_nested_budget_cannot_extend_or_disarm_its_parent() {
        let budget = Budget::new();
        let _outer = budget.enter(Duration::ZERO);
        {
            let _inner = budget.enter(Duration::from_secs(60));
            assert!(budget.expired());
        }
        assert!(budget.expired());
    }

    #[test]
    fn a_shorter_nested_budget_restores_the_parent_on_error() {
        let budget = Budget::new();
        let _outer = budget.enter(Duration::from_secs(60));
        let deadline = budget.deadline.load(Ordering::Relaxed);
        let fail = || -> Result<(), ()> {
            let _inner = budget.enter(Duration::ZERO);
            assert!(budget.expired());
            return Err(());
        };
        assert!(fail().is_err());
        assert_eq!(budget.deadline.load(Ordering::Relaxed), deadline);
    }
}
