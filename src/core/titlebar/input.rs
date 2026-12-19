// Interaction reference: Umbriel (MIT), src/scene/ssd_frame.cpp; see NOTICE.
//
//! Native frame hit testing and pointer actions in the existing scene order.

use std::time::{Duration, Instant};

use poly_config::{ResizePick, TitleBarButton};
use smithay::desktop::{Window, WindowSurfaceType};
use smithay::input::pointer::{CursorImageStatus, Focus, GrabStartData};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, Serial};
use smithay::wayland::shell::wlr_layer::Layer;

use crate::core::Core;
use crate::core::input::resize_grab::{ResizeEdges, ResizeGrab, pick_edges};
use crate::core::layout::LayoutManager;
use crate::state::State;

/// A window hit can belong to a client or to Poly's frame.
pub struct WindowHit {
    pub window: Window,
    pub target: Target,
}

pub enum Target {
    Surface(WlSurface, Point<f64, Logical>),
    Frame {
        id: u64,
        button: Option<TitleBarButton>,
        edges: ResizeEdges,
    },
}

/// Walk Space's actual stack; a top frame blocks all lower clients and frames.
pub fn window_at(core: &Core, location: Point<f64, Logical>) -> Option<WindowHit> {
    let wall_now = Instant::now();
    for window in core.space.elements().rev() {
        // Empty desktop is the common case, and a surface tree traversal per
        // window is the expensive part of a pointer event. The layout records
        // each mapped window's bounds for exactly this test.
        if !bounds_contain(core, window, location) {
            continue;
        }
        let Some(content_origin) = core.space.element_location(window) else {
            continue;
        };
        // Space anchors the window geometry, but surface hit testing starts at
        // the root surface origin, before any client-side shadow insets.
        let surface_origin = content_origin - window.geometry().loc;
        let local = location - surface_origin.to_f64();
        // Menus may overlap their own title bar and must retain precedence.
        if let Some((surface, offset)) = window.surface_under(local, WindowSurfaceType::POPUP) {
            return Some(WindowHit {
                window: window.clone(),
                target: Target::Surface(surface, (surface_origin + offset).to_f64()),
            });
        }
        if let Some(managed) = core.layout.by_window(window) {
            let now = match &managed.output {
                Some(output) => core.output_animation_time(output),
                None => wall_now,
            };
            // The renderer clips frames and client content to workspace cards.
            // A floating frame outside its card cannot steal a neighbour's input.
            if let Some(output) = &managed.output {
                if let (Some(area), Some((_, workspace))) = (
                    core.space.output_geometry(output),
                    core.layout.workspace_of(managed.id),
                ) {
                    let view = core.layout.view(output, area, now);
                    if !view
                        .cards
                        .get(workspace)
                        .is_some_and(|card| return card.rect.to_f64().contains(location))
                    {
                        continue;
                    }
                }
            }
            let height = managed.title_bar_height();
            if height > 0 {
                let outer = Rectangle::new(
                    content_origin - Point::from((0, height)),
                    managed.rect_at(now).size,
                );
                let frame_local = location - outer.loc.to_f64();
                let bar = Rectangle::from_size((outer.size.w, height).into());
                let edges = if !managed.is_tiled() && !managed.maximized {
                    let band = managed.visuals.border_width.clamp(4.0, 12.0) as i32;
                    let expanded = Rectangle::new(
                        outer.loc - Point::from((band, band)),
                        (outer.size.w + band * 2, outer.size.h + band * 2).into(),
                    );
                    if expanded.to_f64().contains(location) {
                        pick_edges(outer, location, ResizePick::Pixels(f64::from(band)))
                    } else {
                        ResizeEdges::empty()
                    }
                } else {
                    ResizeEdges::empty()
                };
                if bar.to_f64().contains(frame_local) || !edges.is_empty() {
                    let button = if edges.is_empty() {
                        super::BarGeometry::new(outer.size.w, height, &managed.visuals.title_bar)
                            .button_at(frame_local)
                    } else {
                        None
                    };
                    return Some(WindowHit {
                        window: window.clone(),
                        target: Target::Frame {
                            id: managed.id,
                            button,
                            edges,
                        },
                    });
                }
            }
        }
        if let Some((surface, offset)) = window.surface_under(local, WindowSurfaceType::ALL) {
            return Some(WindowHit {
                window: window.clone(),
                target: Target::Surface(surface, (surface_origin + offset).to_f64()),
            });
        }
    }
    return None;
}

/// The rectangle `window` occupies in Space, whichever of the two sources is
/// larger: where Space puts it (the layout's copy is only a cached hint), or
/// the layout's recorded hit-testing box.
///
/// Zero-sized or missing values contribute nothing, so a window that has not
/// been mapped yet is never rejected.
fn window_extent(core: &Core, window: &Window) -> Option<Rectangle<i32, Logical>> {
    let mut extent: Option<Rectangle<i32, Logical>> = None;
    let mut merge = |rect: Rectangle<i32, Logical>| {
        if rect.size.w <= 0 || rect.size.h <= 0 {
            return;
        }
        extent = Some(match extent {
            Some(current) => current.merge(rect),
            None => rect,
        });
    };
    if let Some(origin) = core.space.element_location(window) {
        merge(Rectangle::new(
            origin - window.geometry().loc,
            window.geometry().size,
        ));
    }
    if let Some(managed) = core.layout.by_window(window) {
        if let Some(bounds) = core.layout.bounds_of(managed.id) {
            merge(bounds);
        }
    }
    return extent;
}

/// Whether `location` can be inside `window` at all.
///
/// Empty desktop on a busy workspace otherwise pays a surface tree traversal
/// per window for every pointer event. This only skips a window whose two
/// independent extents both miss `location`; the surface tree still decides a
/// hit, so a stale extent can never steal input, only fall back to the slow
/// path when it is the only one that covers the point.
fn bounds_contain(core: &Core, window: &Window, location: Point<f64, Logical>) -> bool {
    return match window_extent(core, window) {
        Some(extent) => extent.to_f64().contains(location),
        None => true,
    };
}

/// Frames may only receive input below Overlay/Top layers and outside grabs.
fn frame_at(core: &Core, location: Point<f64, Logical>) -> Option<WindowHit> {
    if core.is_locked() {
        return None;
    }
    let layers = if core.fullscreen_covers_top(location) {
        &[Layer::Overlay][..]
    } else {
        &[Layer::Overlay, Layer::Top][..]
    };
    if core.layers_under(location, layers).is_some() {
        return None;
    }
    return window_at(core, location)
        .filter(|hit| return matches!(hit.target, Target::Frame { .. }));
}

/// Update feedback after pointer movement; grabs keep their own cursor.
pub fn motion(state: &mut State) {
    let Some(pointer) = state.core.seat.get_pointer() else {
        return;
    };
    if pointer.is_grabbed() {
        return;
    }
    let hit = frame_at(&state.core, pointer.current_location());
    state.core.titlebars.hover = hit.as_ref().and_then(|hit| {
        if let Target::Frame { id, button, .. } = hit.target {
            return button.map(|button| return (id, button));
        }
        return None;
    });
    if let Some(WindowHit {
        target: Target::Frame { edges, .. },
        ..
    }) = hit
    {
        state.core.cursor_status = CursorImageStatus::Named(edges.cursor_icon());
    }
}

/// Consume a native frame click. Buttons act only on a matching release.
pub fn button(state: &mut State, code: u32, pressed: bool, serial: Serial) -> bool {
    if code != 0x110 {
        return false;
    }
    let Some(pointer) = state.core.seat.get_pointer() else {
        return false;
    };
    let location = pointer.current_location();
    if !pressed {
        let Some((id, button)) = state.core.titlebars.press.take() else {
            return false;
        };
        let matches = frame_at(&state.core, location).is_some_and(|hit| return matches!(hit.target, Target::Frame { id: other, button: Some(other_button), .. } if id == other && button == other_button));
        if matches {
            match button {
                TitleBarButton::Minimize => {
                    LayoutManager::minimize_window(state, id);
                }
                TitleBarButton::Maximize => LayoutManager::toggle_maximized(state, Some(id)),
                TitleBarButton::Close => {
                    crate::core::actions::close_window_id(state, id);
                }
            }
        }
        crate::core::layout::queue_window_redraw(state, id);
        return true;
    }
    if pointer.is_grabbed() {
        return false;
    }
    let Some(hit) = frame_at(&state.core, location) else {
        return false;
    };
    let Target::Frame { id, button, edges } = hit.target else {
        return false;
    };
    LayoutManager::focus_window_id(state, id);
    if let Some(button) = button {
        state.core.titlebars.press = Some((id, button));
        state.core.titlebars.hover = Some((id, button));
        state.core.titlebars.last_click = None;
    } else if !edges.is_empty() {
        state.core.titlebars.last_click = None;
        let start = GrabStartData {
            focus: None,
            button: code,
            location,
        };
        if let Some(grab) = ResizeGrab::new(state, &hit.window, edges, start) {
            pointer.set_grab(state, grab, serial, Focus::Clear);
            state.core.cursor_status = CursorImageStatus::Named(edges.cursor_icon());
        }
        state.core.suppressed_buttons.insert(code);
    } else {
        let now = Instant::now();
        let double =
            state
                .core
                .titlebars
                .last_click
                .take()
                .is_some_and(|(last_id, time, point)| {
                    return last_id == id
                        && now.saturating_duration_since(time) <= Duration::from_millis(400)
                        && (point.x - location.x).abs() <= 5.0
                        && (point.y - location.y).abs() <= 5.0;
                });
        if double {
            LayoutManager::toggle_maximized(state, Some(id));
        } else {
            state.core.titlebars.last_click = Some((id, now, location));
            crate::core::actions::start_move(state, code, Some(hit.window));
        }
        state.core.suppressed_buttons.insert(code);
    }
    crate::core::layout::queue_window_redraw(state, id);
    return true;
}
