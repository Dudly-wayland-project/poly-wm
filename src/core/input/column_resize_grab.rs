//! Interactive column-width resizing for scripted layouts (`Mod+MouseRight`).
//!
//! A layout owns column widths, so the compositor cannot resize a column the way
//! it resizes a floating window. Instead the grab translates pointer motion into
//! the layout's own `resize-column` action, one call per pointer frame with the
//! total horizontal delta from the press. The layout decides the limits and
//! what "resize" means (the scrolling example resizes the stored width and
//! restores a maximized column).

use smithay::desktop::Window;
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorImageStatus, GestureHoldBeginEvent, GestureHoldEndEvent,
    GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
    GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData, MotionEvent, PointerGrab,
    PointerInnerHandle, RelativeMotionEvent,
};
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};

use crate::core::layout::LayoutManager;
use crate::state::State;

/// Drag the focused column wider or narrower.
pub struct ColumnResizeGrab {
    start_data: GrabStartData<State>,
    /// The pointer's x when the grab started.
    start_x: f64,
    current_x: f64,
    window: u64,
    output: Output,
    workspace: usize,
    layout: String,
    direction: f64,
    last_delta: f64,
    /// Whether the movement threshold has been crossed.
    started: bool,
}

impl ColumnResizeGrab {
    /// Set up the grab; `None` when no layout declares `resize-column`.
    pub fn new(
        state: &mut State,
        window: &Window,
        start_data: GrabStartData<State>,
    ) -> Option<Self> {
        if !LayoutManager::active_layout_has_action(state, "resize-column") {
            return None;
        }
        let managed = state.core.layout.by_window(window)?;
        if !managed.is_tiled()
            || managed.fullscreen.is_some()
            || managed.minimized
            || managed.layout_hidden
        {
            return None;
        }
        let window = managed.id;
        let now = match &managed.output {
            Some(output) => state.core.output_animation_time(output),
            None => std::time::Instant::now(),
        };
        let rect = managed.rect_at(now);
        let direction =
            if start_data.location.x < f64::from(rect.loc.x) + f64::from(rect.size.w) / 2.0 {
                -1.0
            } else {
                1.0
            };
        let (output, workspace) = state.core.layout.workspace_of(window)?;
        let layout = state.core.layout.layout_name(&output)?.to_owned();
        let start_x = start_data.location.x;
        LayoutManager::run_layout_action(state, "resize-column", &["0".into(), "begin".into()]);
        return Some(Self {
            start_data,
            start_x,
            current_x: start_x,
            window,
            output,
            workspace,
            layout,
            direction,
            last_delta: 0.0,
            started: false,
        });
    }

    /// Apply one frame of horizontal motion to the focused column.
    fn update(&mut self, state: &mut State, x: f64) {
        if !self.valid(state) {
            return;
        }
        if !self.started {
            let threshold = state.core.config.window_drag.threshold;
            if (x - self.start_x).abs() < threshold {
                return;
            }
            self.started = true;
        }
        let dx = ((x - self.start_x) * self.direction).round();
        if dx == self.last_delta {
            return;
        }
        self.last_delta = dx;
        LayoutManager::run_layout_action(
            state,
            "resize-column",
            &[format!("{dx:.0}"), "update".into()],
        );
    }

    fn valid(&self, state: &State) -> bool {
        return state.core.layout.workspace_of(self.window)
            == Some((self.output.clone(), self.workspace))
            && state.core.layout.active_workspace(&self.output) == self.workspace
            && state.core.layout.layout_name(&self.output) == Some(self.layout.as_str())
            && state
                .core
                .last_window_focus
                .as_ref()
                .and_then(|root| return state.core.layout.by_root(root))
                .is_some_and(|window| {
                    return window.id == self.window
                        && window.is_tiled()
                        && !window.minimized
                        && window.fullscreen.is_none();
                });
    }
}

impl PointerGrab<State> for ColumnResizeGrab {
    fn motion(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // No client has pointer focus while the grab is active.
        handle.motion(data, None, event);
        self.current_x = event.location.x;
    }

    fn relative_motion(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, None, event);
    }

    fn button(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);
        if handle.current_pressed().is_empty() {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        details: AxisFrame,
    ) {
        handle.axis(data, details);
    }

    fn frame(&mut self, data: &mut State, handle: &mut PointerInnerHandle<'_, State>) {
        handle.frame(data);
        // PointerGrab runs under the pointer lock: querying PointerHandle here
        // would acquire that lock again. Keep the latest motion in the grab.
        self.update(data, self.current_x);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event);
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event);
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event);
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event);
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event);
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event);
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event);
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event);
    }

    fn start_data(&self) -> &GrabStartData<State> {
        return &self.start_data;
    }

    fn unset(&mut self, data: &mut State) {
        let cancelled = std::mem::take(&mut data.core.grab_cancelled);
        if self.valid(data) {
            let phase = if cancelled { "cancel" } else { "end" };
            LayoutManager::run_layout_action(data, "resize-column", &["0".into(), phase.into()]);
        }
        data.core.cursor_status = CursorImageStatus::default_named();
        data.core.queue_redraw(&self.output);
    }
}
