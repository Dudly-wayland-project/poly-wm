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

/// [`sync_space`] at an explicit time, reusing the placements remembered at
/// `now`. Kept for layout tests that drive animation and Space sync by hand.
#[allow(dead_code)]
pub(super) fn sync_space_at_remembered(state: &mut State, now: Instant) -> usize {
    return sync_space_inner(state, &[], Some(now));
}

/// The animation sampling time of `output` for this sync.
///
/// When the caller supplies explicit per-output times (layout tick and
/// relayout do), use them; otherwise fall back to the stored latest frame time
/// for that output, or to the explicit `default` clock in tests.
fn sync_now(
    state: &State,
    output: &smithay::output::Output,
    nows: &[(smithay::output::Output, Instant)],
    default: Option<Instant>,
) -> Instant {
    if let Some((_, now)) = nows.iter().find(|(entry, _)| return entry == output) {
        return *now;
    }
    match default {
        Some(default) => default,
        None => state.core.output_animation_time(output),
    }
}

/// Sync Space using one sampling instant per output.
pub(super) fn sync_space_for_outputs(
    state: &mut State,
    nows: &[(smithay::output::Output, Instant)],
) -> usize {
    let default = nows.first().map(|(_, now)| return *now);
    return sync_space_inner(state, nows, default);
}

/// Remember what a layout tick or relayout already computed for `output`.
///
/// The renderer's scene build runs a few microseconds later and only calls
/// [`sync_space`] when it changed something; reusing this list means
/// `windows_on_output` (which allocates and, for free layouts, sorts) runs once
/// per frame instead of twice.
#[derive(Clone, Debug)]
pub(super) struct PlacementCache {
    /// Layout generation the list was projected from.
    pub(super) generation: u64,
    /// The scene time the list was projected at.
    pub(super) now: Instant,
    /// Whether any window in the list depends on the sampling instant (a
    /// workspace slide, an open animation or a geometry animation). A static
    /// list can be reused at any time.
    pub(super) animated: bool,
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
    let generation = state.core.layout.placement_generation;
    let view = state.core.layout.view(output, area, now);
    let switching = state
        .core
        .layout
        .outputs
        .get(output)
        .is_some_and(|layout| return layout.is_switching(now));
    let windows = state
        .core
        .layout
        .windows_on_output(output, &view, now, &state.core.space);
    let animated = switching
        || windows.iter().any(|placed| {
            return placed.managed.rect_animated() || placed.managed.open_animation.is_some();
        });
    let placed = windows
        .into_iter()
        .map(|placed| {
            return PlacedSnapshot {
                id: placed.managed.id,
                rect: placed.rect,
                alpha: placed.alpha,
            };
        })
        .collect();
    state.core.layout.placement_cache.insert(
        output.clone(),
        PlacementCache {
            generation,
            now,
            animated,
            placed,
        },
    );
}

/// Refresh the remembered placement of every output at `now`.
///
/// Used by layout tests that drive tick/render timing by hand.
#[cfg_attr(not(test), allow(dead_code))]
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

fn placements(
    state: &mut State,
    nows: &[(smithay::output::Output, Instant)],
    default: Option<Instant>,
) -> Vec<(u64, Point<i32, Logical>)> {
    let mut tiled = Vec::new();
    let mut floating = Vec::new();
    let mut fullscreen = Vec::new();
    let outputs = state.core.space.outputs().cloned().collect::<Vec<_>>();
    for output in outputs {
        let now = sync_now(state, &output, nows, default);
        // A cached list is only stale when the layout changed after it was
        // remembered, or when a placement is animated and was sampled at a
        // different instant. Static layouts therefore reuse the same list on
        // every frame without recomputing `windows_on_output`.
        let cached = state
            .core
            .layout
            .placement_cache
            .get(&output)
            .filter(|cache| {
                return cache.generation == state.core.layout.placement_generation
                    && (!cache.animated || cache.now == now);
            })
            .map(|cache| {
                return cache
                    .placed
                    .iter()
                    .map(|snapshot| return (snapshot.id, snapshot.rect))
                    .collect::<Vec<_>>();
            });
        let placed = match cached {
            Some(placed) => placed
                .into_iter()
                .filter_map(|(id, rect)| {
                    return state
                        .core
                        .layout
                        .windows
                        .get(&id)
                        .map(|managed| return (managed, rect));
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
    let mut fallback = Vec::new();
    for window in state.core.layout.windows.values() {
        if window.minimized || window.layout_hidden || known.contains(&window.id) {
            continue;
        }
        let now = match &window.output {
            Some(output) => sync_now(state, output, nows, default),
            None => default.unwrap_or_else(Instant::now),
        };
        fallback.push((window.id, window.content_rect(window.rect_at(now)).loc));
    }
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
    return sync_space_inner(state, &[], Some(now));
}

fn sync_space_inner(
    state: &mut State,
    nows: &[(smithay::output::Output, Instant)],
    default: Option<Instant>,
) -> usize {
    let desired = placements(state, nows, default);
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
        if changes != 0 {
            state.core.layout.invalidate_placements_after_sync();
        }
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
    if changes != 0 {
        state.core.layout.invalidate_placements_after_sync();
    }
    return changes;
}
