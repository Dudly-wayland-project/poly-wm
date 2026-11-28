//! Track which pixels each SHM buffer still needs, independently of GPU work.
//!
//! Drawing advances the session texture even if copying fails or is deferred.
//! Record that damage immediately for every known buffer, and clear a buffer's
//! backlog only after its pixels were successfully written. Unknown or evicted
//! buffers always need a complete copy; a complete texture says nothing about
//! the contents of a client's newly allocated SHM buffer.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

use smithay::utils::{Physical, Rectangle, Size};

use super::{MAX_TRACKED_BUFFERS, coalesce};

pub(super) struct BufferDamage<Key> {
    pending: HashMap<Key, Vec<Rectangle<i32, Physical>>>,
    order: VecDeque<Key>,
}

impl<Key: Clone + Eq + Hash> BufferDamage<Key> {
    pub(super) fn new() -> Self {
        return Self {
            pending: HashMap::new(),
            order: VecDeque::new(),
        };
    }

    /// Advance all known buffers as soon as the texture changes, even when the
    /// current copy later fails or has to wait for its readback fence.
    pub(super) fn drew(&mut self, fresh: &[Rectangle<i32, Physical>]) {
        for pending in self.pending.values_mut() {
            pending.extend_from_slice(fresh);
            coalesce(pending);
        }
    }

    /// Record client edits and return the pixels missing from this buffer. Keep
    /// those edits in the backlog if the subsequent write fails or is aborted.
    pub(super) fn needed(
        &mut self,
        id: &Key,
        size: Size<i32, Physical>,
        client_damage: &[Rectangle<i32, Physical>],
    ) -> Vec<Rectangle<i32, Physical>> {
        let Some(pending) = self.pending.get_mut(id) else {
            return vec![Rectangle::from_size(size)];
        };
        // Client coordinates are untrusted. Clip with Smithay's saturating
        // intersection before coalescing, whose bounding boxes assume pixels
        // already lie within the output and can safely add location and size.
        let bounds = Rectangle::from_size(size);
        pending.extend(
            client_damage
                .iter()
                .filter_map(|region| return region.intersection(bounds)),
        );
        coalesce(pending);
        return pending.clone();
    }

    /// A successful write makes only this buffer current. Aborted or failed
    /// readbacks must leave every backlog intact.
    pub(super) fn copied(&mut self, id: Key) {
        if !self.pending.contains_key(&id) {
            while self.pending.len() >= MAX_TRACKED_BUFFERS {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.pending.remove(&oldest);
            }
        }
        self.pending.insert(id.clone(), Vec::new());
        self.order.retain(|other| return *other != id);
        self.order.push_back(id);
    }
}

#[cfg(test)]
mod tests {
    use smithay::utils::Point;

    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Physical> {
        return Rectangle::new(Point::from((x, y)), Size::from((w, h)));
    }

    #[test]
    fn a_new_buffer_needs_the_whole_picture_even_after_a_full_paint() {
        let size = Size::from((100, 100));
        let full = Rectangle::from_size(size);
        let mut damage = BufferDamage::new();
        damage.drew(&[full]);
        damage.copied(0);
        damage.drew(&[rect(10, 10, 5, 5)]);
        assert_eq!(damage.needed(&1, size, &[]), vec![full]);
        assert_eq!(damage.needed(&0, size, &[]), vec![rect(10, 10, 5, 5)]);
    }

    #[test]
    fn a_deferred_copy_keeps_other_buffers_missing_the_new_damage() {
        let size = Size::from((100, 100));
        let mut damage = BufferDamage::new();
        damage.copied(0);
        damage.copied(1);
        let first = rect(10, 10, 5, 5);
        damage.drew(&[first]);
        // The fence has not signaled: neither buffer has been updated yet.
        assert_eq!(damage.needed(&0, size, &[]), vec![first]);
        assert_eq!(damage.needed(&1, size, &[]), vec![first]);
        damage.copied(0);
        let second = rect(30, 30, 5, 5);
        damage.drew(&[second]);
        assert_eq!(damage.needed(&0, size, &[]), vec![second]);
        assert_eq!(damage.needed(&1, size, &[]), vec![first, second]);
    }

    #[test]
    fn a_failed_or_aborted_copy_does_not_erase_damage() {
        let size = Size::from((100, 100));
        let mut damage = BufferDamage::new();
        damage.copied(0);
        let first = rect(10, 10, 5, 5);
        damage.drew(&[first]);
        // Copying fails, so there is no call to `copied` before the next draw.
        let second = rect(30, 30, 5, 5);
        damage.drew(&[second]);
        assert_eq!(damage.needed(&0, size, &[]), vec![first, second]);
        assert_eq!(
            damage.needed(&1, size, &[]),
            vec![Rectangle::from_size(size)]
        );
    }

    #[test]
    fn client_damage_is_repaired_even_when_the_scene_did_not_change() {
        let size = Size::from((100, 100));
        let mut damage = BufferDamage::new();
        damage.copied(0);
        assert!(damage.needed(&0, size, &[]).is_empty());
        let client_damage = rect(50, 30, 5, 5);
        assert_eq!(
            damage.needed(&0, size, &[client_damage]),
            vec![client_damage]
        );
        // A failed copy must not forget that the client overwrote these pixels.
        assert_eq!(damage.needed(&0, size, &[]), vec![client_damage]);
        damage.drew(&[rect(10, 10, 5, 5)]);
        assert_eq!(
            damage.needed(&0, size, &[]),
            vec![client_damage, rect(10, 10, 5, 5)]
        );
    }

    #[test]
    fn evicted_buffers_are_copied_in_full_without_forgetting_the_others() {
        let size = Size::from((100, 100));
        let mut damage = BufferDamage::new();
        for id in 0..MAX_TRACKED_BUFFERS {
            damage.copied(id);
        }
        // Reusing buffer 0 makes buffer 1 the least recently written.
        damage.copied(0);
        let fresh = rect(10, 10, 5, 5);
        damage.drew(&[fresh]);
        damage.copied(MAX_TRACKED_BUFFERS);
        assert_eq!(damage.pending.len(), MAX_TRACKED_BUFFERS);
        assert_eq!(damage.order.len(), MAX_TRACKED_BUFFERS);
        assert_eq!(damage.needed(&0, size, &[]), vec![fresh]);
        assert_eq!(
            damage.needed(&1, size, &[]),
            vec![Rectangle::from_size(size)]
        );
        assert!(damage.needed(&MAX_TRACKED_BUFFERS, size, &[]).is_empty());
    }

    #[test]
    fn client_damage_is_clipped_before_backlog_coalescing() {
        let size = Size::from((100, 100));
        let mut damage = BufferDamage::new();
        damage.copied(0);
        let oversized = vec![rect(90, 95, i32::MAX, i32::MAX); 17];
        assert_eq!(
            damage.needed(&0, size, &oversized),
            vec![rect(90, 95, 10, 5)]
        );
        damage.copied(1);
        assert!(
            damage
                .needed(&1, size, &[rect(i32::MAX, i32::MAX, 1, 1)])
                .is_empty()
        );
    }

    #[test]
    fn delayed_buffers_keep_a_bounded_backlog() {
        let mut damage = BufferDamage::new();
        damage.copied(0);
        for x in 0..1000 {
            damage.drew(&[rect(x, 0, 1, 1)]);
        }
        let needed = damage.needed(&0, Size::from((2000, 100)), &[]);
        assert!(needed.len() <= super::super::MAX_READBACK_REGIONS);
        for x in 0..1000 {
            assert!(
                needed
                    .iter()
                    .any(|region| return region.contains(Point::from((x, 0))))
            );
        }
    }
}
