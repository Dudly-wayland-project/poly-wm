//! Incremental projection into Smithay Space.
//!
//! Space owns mapping and stacking. A snapshot of its actual order lets a sync
//! move only entries whose predecessor changed, while a location cache avoids
//! repeated linear Space lookups for unchanged windows. Moving a window uses
//! `relocate_element`, which preserves its activation and stacking position.

use super::*;

/// How far outside a window's surface tree the hit-testing bounds reach.
///
/// Client-side shadows and later geometry changes stay well inside this, so the
/// box never rejects a window that Space would have hit; it only has to exclude
/// the empty desktop around it.
const BOUNDS_SLACK: i32 = 128;

#[derive(Clone, Copy)]
struct Neighbours {
    below: Option<u64>,
    above: Option<u64>,
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn sync_space(state: &mut State) -> usize {
    return sync_space_at(state, Instant::now());
}

/// [`sync_space_at`] that reuses the placements remembered at `now`.
///
/// Used right after a tick or relayout already ran `windows_on_output` for the
/// same time; the renderer's scene build then reuses the cache again, so one
/// frame pays for the placement once.
pub(super) fn sync_space_at_remembered(state: &mut State, now: Instant) -> usize {
    return sync_space_inner(state, now);
}

/// Remember what a layout tick or relayout already computed for `output`.
///
/// The renderer's scene build runs a few microseconds later and only calls
/// [`sync_space`] when it changed something; reusing this list means
/// `windows_on_output` (which allocates and, for free layouts, sorts) runs once
/// per frame instead of twice.
#[derive(Clone, Debug)]
pub(super) struct PlacementCache {
    /// The scene time the list was projected at.
    pub(super) now: Instant,
    /// Managed windows in draw order, as produced by `windows_on_output`.
    pub(super) placed: Vec<PlacedSnapshot>,
}

/// The parts of a [`PlacedWindow`] a Space sync needs.
#[derive(Clone, Copy, Debug)]
pub(super) struct PlacedSnapshot {
    pub(super) id: u64,
    pub(super) rect: Rectangle<i32, Logical>,
    /// `alpha_at(now)` at the remembered instant, for the renderer's reuse of
    /// the list (see [`LayoutManager::placed_windows`]).
    pub(super) alpha: f32,
}

pub(super) fn remember(state: &mut State, output: &smithay::output::Output, now: Instant) {
    let Some(area) = state.core.space.output_geometry(output) else {
        return;
    };
    let view = state.core.layout.view(output, area, now);
    let placed = state
        .core
        .layout
        .windows_on_output(output, &view, now, &state.core.space)
        .into_iter()
        .map(|placed| {
            return PlacedSnapshot {
                id: placed.managed.id,
                rect: placed.rect,
                alpha: placed.alpha,
            };
        })
        .collect();
    state
        .core
        .layout
        .placement_cache
        .insert(output.clone(), PlacementCache { now, placed });
}

/// Refresh the remembered placement of every output at `now`.
///
/// Called by a layout tick or relayout before the renderer builds its scene, so
/// the scene and the following Space sync agree on the rectangles.
pub(super) fn remember_placements(state: &mut State, now: Instant) {
    let outputs = state.core.space.outputs().cloned().collect::<Vec<_>>();
    for output in &outputs {
        remember(state, output, now);
    }
    // Outputs that went away must not keep a list around.
    state
        .core
        .layout
        .placement_cache
        .retain(|output, _| return outputs.contains(output));
}

fn placements(state: &mut State, now: Instant) -> Vec<(u64, Point<i32, Logical>)> {
    let mut tiled = Vec::new();
    let mut floating = Vec::new();
    let mut fullscreen = Vec::new();
    let outputs = state.core.space.outputs().cloned().collect::<Vec<_>>();
    for output in outputs {
        // A cached list computed at exactly this time cannot be stale: nothing
        // between the layout tick that stored it and this sync changed the
        // layout without going through another tick (which would refresh it).
        let cached = state
            .core
            .layout
            .placement_cache
            .get(&output)
            .filter(|cache| return cache.now == now)
            .map(|cache| return cache.placed.clone());
        let placed = match cached {
            Some(placed) => placed
                .into_iter()
                .filter_map(|snapshot| {
                    return state
                        .core
                        .layout
                        .windows
                        .get(&snapshot.id)
                        .map(|managed| return (managed, snapshot.rect));
                })
                .collect::<Vec<_>>(),
            None => {
                let Some(area) = state.core.space.output_geometry(&output) else {
                    continue;
                };
                let view = state.core.layout.view(&output, area, now);
                state
                    .core
                    .layout
                    .windows_on_output(&output, &view, now, &state.core.space)
                    .into_iter()
                    .map(|placed| return (placed.managed, placed.rect))
                    .collect()
            }
        };
        for (managed, rect) in placed {
            let entry = (managed.id, managed.content_rect(rect).loc);
            if managed.fullscreen == Some(FullscreenMode::Fullscreen) {
                fullscreen.push(entry);
            } else if managed.is_tiled() && !managed.maximized {
                tiled.push(entry);
            } else {
                floating.push(entry);
            }
        }
    }
    tiled.extend(floating);
    tiled.extend(fullscreen);
    let mut known = HashSet::with_capacity(tiled.len());
    tiled.retain(|(id, _)| return known.insert(*id));
    // Windows without an output/list still need a mapping. A stable fallback
    // order prevents HashMap iteration changes from causing spurious raises.
    let mut fallback = state
        .core
        .layout
        .windows
        .values()
        .filter(|window| {
            return !window.minimized && !window.layout_hidden && !known.contains(&window.id);
        })
        .map(|window| return (window.id, window.content_rect(window.rect_at(now)).loc))
        .collect::<Vec<_>>();
    fallback.sort_unstable_by_key(|(id, _)| return *id);
    tiled.extend(fallback);
    return tiled;
}

fn relocate_if_needed(state: &mut State, id: u64, location: Point<i32, Logical>) -> usize {
    if state.core.layout.space_locations.get(&id) == Some(&location) {
        return 0;
    }
    let window = &state.core.layout.windows[&id].window;
    state.core.space.relocate_element(window, location);
    state.core.layout.space_locations.insert(id, location);
    remember_bounds(state, id, location);
    return 1;
}

/// Record where Space keeps `id`, for hit testing.
///
/// `location` is the Space location of the window's content; the box covers the
/// whole surface tree (client-side shadows included), because that is what
/// `Window::surface_under` traverses. It is only a prefilter: a caller that
/// needs a hit still asks the surface tree.
pub(super) fn remember_bounds(state: &mut State, id: u64, location: Point<i32, Logical>) {
    let Some(managed) = state.core.layout.windows.get(&id) else {
        return;
    };
    let surface_origin = location - managed.window.geometry().loc;
    // A window before its first buffer has no committed geometry yet; the
    // layout rectangle is known even then.
    let size = match managed.window.geometry().size {
        size if size.w > 0 && size.h > 0 => size,
        _ => managed.target_rect.size,
    };
    // The recorded box is a prefilter, never a hit test: keep it generous so a
    // client that changes its geometry or shadow insets after the last sync is
    // still tested.
    let padding = BOUNDS_SLACK;
    let mut bounds = Rectangle::new(
        surface_origin - Point::from((padding, padding)),
        (size.w + 2 * padding, size.h + 2 * padding).into(),
    );
    if let Some(root) = managed.window.wl_surface() {
        let tree = smithay::desktop::utils::bbox_from_surface_tree(&root, surface_origin);
        if tree.size.w > 0 && tree.size.h > 0 {
            bounds = bounds.merge(tree);
        }
    }
    state.core.layout.space_bounds.insert(id, bounds);
}

/// Return the number of native mapping, movement and stacking operations.
/// The explicit clock keeps animation and workspace-slide regressions exact.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn sync_space_at(state: &mut State, now: Instant) -> usize {
    return sync_space_inner(state, now);
}

fn sync_space_inner(state: &mut State, now: Instant) -> usize {
    let desired = placements(state, now);
    // Every placement was just resolved against the current time, so the
    // bounding boxes are exact for this frame; refresh the moved one
    // (relocations do it too; this covers windows that only gained a size).
    for (id, target) in &desired {
        // `desired` already holds the Space location (the content origin).
        if state.core.layout.space_locations.get(id) != Some(target) {
            remember_bounds(state, *id, *target);
        }
    }
    let known = desired
        .iter()
        .map(|(id, _)| return *id)
        .collect::<HashSet<_>>();
    let mut changes = 0;
    let mut current = Vec::with_capacity(known.len());
    let mut hidden = Vec::new();
    let mut unmanaged = false;
    let mut unmanaged_above_bottom = false;
    for window in state.core.space.elements() {
        let id = window
            .wl_surface()
            .and_then(|root| return state.core.layout.roots.get(root.as_ref()))
            .copied();
        match id {
            Some(id) if known.contains(&id) => current.push(id),
            Some(_) => hidden.push(window.clone()),
            None => {
                unmanaged = true;
                unmanaged_above_bottom |= !current.is_empty();
            }
        }
    }
    for window in hidden {
        state.core.space.unmap_elem(&window);
        changes += 1;
    }
    if !unmanaged_above_bottom
        && current
            .iter()
            .copied()
            .eq(desired.iter().map(|(id, _)| return *id))
    {
        // Animation ticks and unchanged arrangements need no temporary stack
        // index. Most frames only move a few windows and keep the same order.
        for (id, location) in desired {
            changes += relocate_if_needed(state, id, location);
        }
        state
            .core
            .layout
            .space_locations
            .retain(|id, _| return known.contains(id));
        state
            .core
            .layout
            .space_bounds
            .retain(|id, _| return known.contains(id));
        state.core.layout.dirty_space = false;
        return changes;
    }
    let mut links = HashMap::with_capacity(known.len());
    for (index, id) in current.iter().enumerate() {
        links.insert(
            *id,
            Neighbours {
                below: index.checked_sub(1).map(|index| return current[index]),
                above: current.get(index + 1).copied(),
            },
        );
    }
    let mut bottom = current.first().copied();
    let mut top = current.last().copied();
    let mut previous = None;
    for (id, location) in desired {
        let newly_mapped = match links.entry(id) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(Neighbours {
                    below: top,
                    above: None,
                });
                true
            }
            std::collections::hash_map::Entry::Occupied(_) => false,
        };
        if newly_mapped {
            let window = &state.core.layout.windows[&id].window;
            state
                .core
                .space
                .map_element(window.clone(), location, false);
            changes += 1;
            state.core.layout.space_locations.insert(id, location);
            remember_bounds(state, id, location);
            if let Some(top) = top {
                links
                    .get_mut(&top)
                    .expect("the Space snapshot contains its top")
                    .above = Some(id);
            } else {
                bottom = Some(id);
            }
            top = Some(id);
        } else {
            changes += relocate_if_needed(state, id, location);
        }

        let neighbours = links[&id];
        if neighbours.below != previous || (previous.is_none() && unmanaged_above_bottom) {
            let window = &state.core.layout.windows[&id].window;
            let above_unmanaged = unmanaged && previous.is_none();
            if above_unmanaged {
                // Anchor the bottom managed window above every unmanaged one;
                // later entries only need their ordinary predecessor repair.
                state.core.space.raise_element(window, false);
            } else if let Some(previous) = previous {
                let reference = &state.core.layout.windows[&previous].window;
                state
                    .core
                    .space
                    .raise_element_above(window, reference, false);
            } else {
                state.core.space.lower_element(window);
            }
            changes += 1;
            // Maintain a temporary linked order in O(1) per move; repeated
            // vector searches would make a reversed stack quadratic here too.
            if let Some(below) = neighbours.below {
                links
                    .get_mut(&below)
                    .expect("a predecessor belongs to the snapshot")
                    .above = neighbours.above;
            } else {
                bottom = neighbours.above;
            }
            if let Some(above) = neighbours.above {
                links
                    .get_mut(&above)
                    .expect("a successor belongs to the snapshot")
                    .below = neighbours.below;
            } else {
                top = neighbours.below;
            }
            let below = if above_unmanaged { top } else { previous };
            let above = below
                .and_then(|id| return links[&id].above)
                .or_else(|| return if below.is_none() { bottom } else { None });
            if let Some(below) = below {
                links
                    .get_mut(&below)
                    .expect("the insertion predecessor is mapped")
                    .above = Some(id);
            } else {
                bottom = Some(id);
            }
            if let Some(above) = above {
                links
                    .get_mut(&above)
                    .expect("the insertion successor is mapped")
                    .below = Some(id);
            } else {
                top = Some(id);
            }
            links.insert(id, Neighbours { below, above });
        }
        previous = Some(id);
    }
    state
        .core
        .layout
        .space_locations
        .retain(|id, _| return known.contains(id));
    state
        .core
        .layout
        .space_bounds
        .retain(|id, _| return known.contains(id));
    state.core.layout.dirty_space = false;
    return changes;
}
