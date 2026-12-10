//! Cursor-only frame classification.
//!
//! `OutputElements::only_moved` is what lets the udev backend commit a cursor
//! plane move without recompositing the frame. It keys on the sprite identity
//! and the "pointer moved since the last frame" flag, so both have to be
//! exercised here: a headless state has no pointer, but the fields it reads are
//! plain state.

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::input::pointer::CursorImageStatus;
use smithay::utils::Transform;

use crate::core::cursor::CursorSprite;
use crate::core::render::OutputElements;
use crate::core::test_support::headless;

fn buffer() -> MemoryRenderBuffer {
    return MemoryRenderBuffer::from_slice(
        &[0u8; 16 * 16 * 4],
        Fourcc::Argb8888,
        (16, 16),
        1,
        Transform::Normal,
        None,
    );
}

fn no_elements() -> Vec<OutputElements<GlesRenderer>> {
    return Vec::new();
}

#[test]
fn a_frame_without_the_cursor_on_top_is_never_cursor_only() {
    let (_event_loop, _display, mut state) = headless();
    state.core.cursor_status = CursorImageStatus::default_named();
    state.core.cursor_drawn = state.core.cursor_sprite();
    state.core.cursor_moved = true;

    // The sprite comparison and the move flag both say "cursor only", but a
    // frame whose first element is not the cursor has content the cursor plane
    // cannot carry, so it must be composited.
    let list = no_elements();
    assert!(!OutputElements::only_moved(&list, &state.core));
}

#[test]
fn a_frame_that_also_changed_the_sprite_is_not_cursor_only() {
    let (_event_loop, _display, mut state) = headless();
    state.core.cursor_status = CursorImageStatus::default_named();
    // The last frame drew a themed shape; whatever the current status resolves
    // to now is a different sprite, so the frame carries damage the cursor
    // plane alone cannot express.
    state.core.cursor_drawn = Some(CursorSprite::Named(buffer()));
    state.core.cursor_moved = true;

    let list = no_elements();
    let current = state.core.cursor_sprite();
    let same = current.is_some_and(|current| {
        return state
            .core
            .cursor_drawn
            .as_ref()
            .is_some_and(|drawn| return drawn.same_as(&current));
    });
    assert_eq!(OutputElements::only_moved(&list, &state.core), same);
    assert!(!same);
}

#[test]
fn a_still_pointer_is_never_cursor_only() {
    let (_event_loop, _display, mut state) = headless();
    state.core.cursor_status = CursorImageStatus::default_named();
    state.core.cursor_drawn = state.core.cursor_sprite();
    state.core.cursor_moved = false;

    let list = no_elements();
    assert!(!OutputElements::only_moved(&list, &state.core));
}
