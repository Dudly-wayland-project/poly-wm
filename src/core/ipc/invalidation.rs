//! Categories whose event-stream snapshots may differ from the last broadcast.
//!
//! Mutation owners invalidate categories; the post-dispatch IPC phase consumes
//! them once, coalescing a batch of changes. Focus is compared by stable window
//! id and output handle so pointer motion needs neither window metadata nor
//! cloned output descriptions. Direct IPC queries always read the live state.

use smithay::output::Output;

use crate::core::layout::{LayoutManager, focused_id};
use crate::state::State;

/// Focus dependencies of the workspace and window snapshots.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Focus {
    window: Option<u64>,
    output: Option<Output>,
}

impl Focus {
    pub(super) fn capture(state: &State) -> Self {
        return Self {
            window: focused_id(state),
            output: LayoutManager::active_output(state),
        };
    }
}

/// Snapshot categories to rebuild before broadcasting a diff.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Dirty {
    pub(super) windows: bool,
    pub(super) workspaces: bool,
    pub(super) outputs: bool,
}

impl Dirty {
    pub(super) fn is_empty(self) -> bool {
        return !self.windows && !self.workspaces && !self.outputs;
    }
}

/// Pending invalidations, retained even while no client is subscribed.
pub(crate) struct Invalidation {
    dirty: Dirty,
    focus: Focus,
}

impl Default for Invalidation {
    fn default() -> Self {
        let mut invalidation = Self {
            dirty: Dirty::default(),
            focus: Focus::default(),
        };
        invalidation.outputs();
        return invalidation;
    }
}

impl Invalidation {
    /// A mapped window's title or app id may have changed.
    pub(crate) fn windows(&mut self) {
        self.dirty.windows = true;
    }

    /// Window membership, flags, workspace order or layout may have changed.
    pub(crate) fn layout(&mut self) {
        self.dirty.windows = true;
        self.dirty.workspaces = true;
    }

    /// Output descriptions or topology changed, possibly moving windows too.
    pub(crate) fn outputs(&mut self) {
        self.layout();
        self.dirty.outputs = true;
    }

    /// Consume this batch, also noticing focus changes without metadata reads.
    pub(super) fn take(&mut self, focus: Focus) -> Dirty {
        if self.focus.window != focus.window {
            self.layout();
        } else if self.focus.output != focus.output {
            self.dirty.workspaces = true;
        }
        self.focus = focus;
        return std::mem::take(&mut self.dirty);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_snapshot_and_repeated_invalidations_are_coalesced() {
        let mut invalidation = Invalidation::default();
        assert_eq!(
            invalidation.take(Focus::default()),
            Dirty {
                windows: true,
                workspaces: true,
                outputs: true,
            }
        );
        assert!(invalidation.take(Focus::default()).is_empty());
        for _ in 0..10 {
            invalidation.windows();
            invalidation.layout();
        }
        assert_eq!(
            invalidation.take(Focus::default()),
            Dirty {
                windows: true,
                workspaces: true,
                outputs: false,
            }
        );
        assert!(invalidation.take(Focus::default()).is_empty());
    }

    #[test]
    fn metadata_does_not_invalidate_workspaces_or_outputs() {
        let mut invalidation = Invalidation::default();
        invalidation.take(Focus::default());
        invalidation.windows();
        assert_eq!(
            invalidation.take(Focus::default()),
            Dirty {
                windows: true,
                workspaces: false,
                outputs: false,
            }
        );
    }

    #[test]
    fn window_focus_invalidates_both_dependent_categories() {
        let mut invalidation = Invalidation::default();
        invalidation.take(Focus::default());
        assert_eq!(
            invalidation.take(Focus {
                window: Some(7),
                output: None
            }),
            Dirty {
                windows: true,
                workspaces: true,
                outputs: false,
            }
        );
        assert!(
            invalidation
                .take(Focus {
                    window: Some(7),
                    output: None
                })
                .is_empty()
        );
        assert_eq!(
            invalidation.take(Focus::default()),
            Dirty {
                windows: true,
                workspaces: true,
                outputs: false,
            }
        );
    }

    #[test]
    fn pointer_output_changes_only_invalidate_workspaces() {
        use smithay::output::{PhysicalProperties, Subpixel};

        let output = Output::new(
            "test".to_owned(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: String::new(),
                model: String::new(),
                serial_number: String::new(),
            },
        );
        let mut invalidation = Invalidation::default();
        invalidation.take(Focus::default());
        assert_eq!(
            invalidation.take(Focus {
                window: None,
                output: Some(output.clone())
            }),
            Dirty {
                windows: false,
                workspaces: true,
                outputs: false,
            }
        );
        assert!(
            invalidation
                .take(Focus {
                    window: None,
                    output: Some(output)
                })
                .is_empty()
        );
    }

    #[test]
    fn topology_changes_invalidate_every_dependent_category() {
        let mut invalidation = Invalidation::default();
        invalidation.take(Focus::default());
        invalidation.outputs();
        assert_eq!(
            invalidation.take(Focus::default()),
            Dirty {
                windows: true,
                workspaces: true,
                outputs: true,
            }
        );
    }
}
