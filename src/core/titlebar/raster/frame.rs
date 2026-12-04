//! Reuse finished title pixels during resize without stretching text or controls.
//!
//! A new width can arrive before the helper finishes the preceding one. Only
//! the plate follows that width immediately; cached glyphs retain their size,
//! the title stays centered and controls stay on their configured edge.

use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::utils::{Logical, Point, Rectangle, Size};

use super::{Key, Raster};
use crate::core::titlebar::BarGeometry;

/// One unscaled source region and its placement in the requested logical bar.
pub struct Part {
    pub buffer: MemoryRenderBuffer,
    pub source: Rectangle<i32, Logical>,
    pub destination: Rectangle<i32, Logical>,
}

impl Part {
    /// Apply the opening animation, rounding shared edges consistently.
    pub fn place(
        &self,
        size: Size<i32, Logical>,
        bar: Rectangle<i32, Logical>,
    ) -> Rectangle<i32, Logical> {
        let map = |x: i32, y: i32| {
            return bar.loc
                + Point::from((
                    (f64::from(x) * f64::from(bar.size.w) / f64::from(size.w.max(1))).round()
                        as i32,
                    (f64::from(y) * f64::from(bar.size.h) / f64::from(size.h.max(1))).round()
                        as i32,
                ));
        };
        return Rectangle::from_extremities(
            map(self.destination.loc.x, self.destination.loc.y),
            map(
                self.destination.loc.x + self.destination.size.w,
                self.destination.loc.y + self.destination.size.h,
            ),
        );
    }
}

impl Raster {
    /// Front-to-back regions for this frame; resize never rescales cached glyphs.
    pub fn parts(&self, key: &Key) -> Vec<Part> {
        let size = (key.width, key.height).into();
        if self.size == size {
            return vec![Part {
                buffer: self.buffer.clone(),
                source: Rectangle::from_size(self.size),
                destination: Rectangle::from_size(size),
            }];
        }
        let Some(background) = self.cached_resize_background(key) else {
            // Allocation can be refused at the cache budget. Keep showing the
            // last complete frame rather than making the title bar disappear.
            return vec![Part {
                buffer: self.buffer.clone(),
                source: Rectangle::from_size(self.size),
                destination: Rectangle::from_size(size),
            }];
        };
        let mut overlays = Vec::with_capacity(4);
        if self.size.h == size.h {
            let previous = BarGeometry::new(self.size.w, self.size.h, &self.key.style);
            let current = BarGeometry::new(key.width, key.height, &key.style);
            if self.key.title == key.title
                && self.key.style == key.style
                && self.key.focused == key.focused
            {
                // The cached title may already be ellipsized. Clip it to the
                // new title area until its newly shaped version is ready.
                let shift = Point::<i32, Logical>::from(((key.width - self.size.w) / 2, 0));
                let title = Rectangle::new(previous.title.loc + shift, previous.title.size);
                if let Some(destination) = title.intersection(current.title) {
                    overlays.push(Part {
                        buffer: self.buffer.clone(),
                        source: Rectangle::new(destination.loc - shift, destination.size),
                        destination,
                    });
                }
            }
            if self.key.style == key.style
                && self.key.focused == key.focused
                && self.key.maximized == key.maximized
                && self.key.can_maximize == key.can_maximize
                && self.key.hover == key.hover
                && self.key.pressed == key.pressed
                && self.key.radii == key.radii
            {
                for (button, destination) in current.buttons {
                    if let Some((_, source)) = previous.buttons.iter().find(|(previous, rect)| {
                        return *previous == button && rect.size == destination.size;
                    }) {
                        overlays.push(Part {
                            buffer: self.buffer.clone(),
                            source: *source,
                            destination,
                        });
                    }
                }
            }
        }
        // Use the new plate only where the old title/control pixels do not
        // cover it. Compositing two translucent copies of the same plate would
        // otherwise darken the retained text and controls during a resize.
        let remaining = Rectangle::from_size(size)
            .subtract_rects(overlays.iter().map(|part| return part.destination));
        let center_right = size.w - background.right_width;
        let center = Rectangle::new(
            (background.left_width, 0).into(),
            (center_right - background.left_width, size.h).into(),
        );
        let left = Rectangle::new((0, 0).into(), (background.left_width, size.h).into());
        let right = Rectangle::new(
            (center_right, 0).into(),
            (background.right_width, size.h).into(),
        );
        let mut parts = Vec::with_capacity(remaining.len().saturating_mul(3) + overlays.len());
        for rect in remaining {
            if let (Some(buffer), Some(destination)) =
                (background.left.as_ref(), rect.intersection(left))
            {
                parts.push(Part {
                    buffer: buffer.clone(),
                    source: destination,
                    destination,
                });
            }
            if let Some(destination) = rect.intersection(center) {
                parts.push(Part {
                    buffer: background.center.clone(),
                    source: Rectangle::new(
                        (0, destination.loc.y).into(),
                        (1, destination.size.h).into(),
                    ),
                    destination,
                });
            }
            if let (Some(buffer), Some(destination)) =
                (background.right.as_ref(), rect.intersection(right))
            {
                parts.push(Part {
                    buffer: buffer.clone(),
                    source: Rectangle::new(
                        (destination.loc.x - center_right, destination.loc.y).into(),
                        destination.size,
                    ),
                    destination,
                });
            }
        }
        parts.extend(overlays);
        return parts;
    }
}
