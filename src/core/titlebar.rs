// Frame layout and interaction reference: Umbriel (MIT),
// src/scene/ssd_frame_geometry.{h,cpp}; see NOTICE.
//
//! Shared frame geometry and decoration negotiation.
//!
//! Layout rectangles include the bar. Smithay Space and protocol sizes describe
//! client content. All conversions live here so input and rendering agree.

use std::sync::Mutex;

pub mod input;
pub mod raster;
mod theme;

use poly_config::{TitleBar, TitleBarButton, TitleBarButtonPosition};
use smithay::desktop::Window;
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::compositor::with_states;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;

/// Old KDE decoration preference, used only without xdg-decoration.
#[derive(Default)]
pub struct KdePreference(pub Option<bool>);

/// Store protocol state with the surface, which owns its lifetime.
pub fn set_kde_preference(surface: &WlSurface, preference: Option<bool>) {
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing(|| return Mutex::new(KdePreference::default()));
        if let Some(value) = states.data_map.get::<Mutex<KdePreference>>() {
            match value.lock() {
                Ok(mut value) => value.0 = preference,
                Err(err) => {
                    tracing::warn!("recovering poisoned KDE decoration state");
                    err.into_inner().0 = preference;
                }
            }
        }
    });
}

/// The selected decoration preference, giving xdg-decoration priority.
pub fn preference(window: &Window) -> Option<bool> {
    let toplevel = window.toplevel()?;
    let xdg = toplevel.with_pending_state(|pending| return pending.decoration_mode);
    if let Some(mode) = xdg {
        return Some(mode == Mode::ServerSide);
    }
    return with_states(toplevel.wl_surface(), |states| {
        let value = states.data_map.get::<Mutex<KdePreference>>()?;
        return match value.lock() {
            Ok(value) => value.0,
            Err(err) => err.into_inner().0,
        };
    });
}

/// Resolve the reserved height before a window has entered the layout table.
pub fn height(window: &Window, visuals: &super::render::visual::WindowVisuals) -> i32 {
    let preference = if visuals.no_csd {
        preference(window)
    } else {
        Some(false)
    };
    return if visuals.title_bar.mode.visible(preference) {
        visuals.title_bar.height
    } else {
        0
    };
}

/// Convert an outer allocation to its content rectangle, retaining one pixel.
pub fn content_rect(mut outer: Rectangle<i32, Logical>, height: i32) -> Rectangle<i32, Logical> {
    let height = height.clamp(0, outer.size.h.saturating_sub(1).max(0));
    outer.loc.y = outer.loc.y.saturating_add(height);
    outer.size.h = (outer.size.h - height).max(1);
    return outer;
}

/// Add the bar to a client size without overflowing malformed size hints.
pub fn outer_size(mut content: Size<i32, Logical>, height: i32) -> Size<i32, Logical> {
    content.h = content.h.max(1).saturating_add(height.max(0));
    return content;
}

/// Button rectangles and remaining title space, relative to the outer origin.
#[derive(Debug)]
pub struct BarGeometry {
    /// Button hit targets (also used for painting).
    pub buttons: Vec<(TitleBarButton, Rectangle<i32, Logical>)>,
    /// Available title area.
    pub title: Rectangle<i32, Logical>,
}

impl BarGeometry {
    /// Fit controls into a bar; narrow windows retain the outermost buttons.
    pub fn new(width: i32, height: i32, style: &TitleBar) -> Self {
        let size = (height - 8).clamp(8, 32).min(width.max(0));
        let gap = 4;
        let padding = 4;
        let mut buttons = Vec::with_capacity(3);
        let mut used = padding;
        for button in style.buttons.iter().rev() {
            if size == 0 || used + size + padding > width {
                break;
            }
            let x = match style.button_position {
                TitleBarButtonPosition::Left => used,
                TitleBarButtonPosition::Right => width - used - size,
            };
            buttons.push((
                *button,
                Rectangle::new((x, (height - size) / 2).into(), (size, size).into()),
            ));
            used += size + gap;
        }
        let left = if style.button_position == TitleBarButtonPosition::Left {
            used + padding
        } else {
            8
        };
        let right = if style.button_position == TitleBarButtonPosition::Right {
            used + padding
        } else {
            8
        };
        return Self {
            buttons,
            title: Rectangle::new(
                (left, 0).into(),
                ((width - left - right).max(0), height).into(),
            ),
        };
    }

    /// Control under a point in bar coordinates.
    pub fn button_at(&self, point: Point<f64, Logical>) -> Option<TitleBarButton> {
        return self
            .buttons
            .iter()
            .find_map(|(button, rect)| return rect.to_f64().contains(point).then_some(*button));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_stays_inside_allocation() {
        let rect = Rectangle::new((20, 30).into(), (800, 600).into());
        let content = content_rect(rect, 28);
        assert_eq!(content, Rectangle::new((20, 58).into(), (800, 572).into()));
        assert_eq!(outer_size(content.size, 28), rect.size);
        assert_eq!(
            content_rect(Rectangle::from_size((1, 1).into()), 28).size.h,
            1
        );
    }

    #[test]
    fn controls_mirror_and_fit_narrow_windows() {
        let mut style = TitleBar::default();
        for side in [TitleBarButtonPosition::Left, TitleBarButtonPosition::Right] {
            style.button_position = side;
            let geometry = BarGeometry::new(60, 28, &style);
            assert_eq!(geometry.buttons[0].0, TitleBarButton::Close);
            for (button, rect) in &geometry.buttons {
                assert!(rect.loc.x >= 0 && rect.loc.x + rect.size.w <= 60);
                assert_eq!(
                    geometry.button_at(rect.loc.to_f64() + Point::from((1.0, 1.0))),
                    Some(*button)
                );
            }
        }
    }
}
