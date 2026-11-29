//! Incremental projection into Smithay Space.
//!
//! Space owns mapping and stacking. A snapshot of its actual order lets a sync
//! move only entries whose predecessor changed, while a location cache avoids
//! repeated linear Space lookups for unchanged windows. Moving a window uses
//! `relocate_element`, which preserves its activation and stacking position.

use super::*;

#[derive(Clone, Copy)]
struct Neighbours {
    below: Option<u64>,
    above: Option<u64>,
}

pub(super) fn sync_space(state: &mut State) -> usize {
    return sync_space_at(state, Instant::now());
}

fn placements(state: &State, now: Instant) -> Vec<(u64, Point<i32, Logical>)> {
    let mut tiled = Vec::new();
    let mut floating = Vec::new();
    let mut fullscreen = Vec::new();
    for output in state.core.space.outputs() {
        let Some(area) = state.core.space.output_geometry(output) else {
            continue;
        };
        let view = state.core.layout.view(output, area, now);
        for placed in state
            .core
            .layout
            .windows_on_output(output, &view, now, &state.core.space)
        {
            let entry = (
                placed.managed.id,
                placed.managed.content_rect(placed.rect).loc,
            );
            if placed.managed.fullscreen == Some(FullscreenMode::Fullscreen) {
                fullscreen.push(entry);
            } else if placed.managed.is_tiled() && !placed.managed.maximized {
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
        .filter(|window| return !window.minimized && !known.contains(&window.id))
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
    return 1;
}

/// Return the number of native mapping, movement and stacking operations.
/// The explicit clock keeps animation and workspace-slide regressions exact.
pub(super) fn sync_space_at(state: &mut State, now: Instant) -> usize {
    let desired = placements(state, now);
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
    state.core.layout.dirty_space = false;
    return changes;
}
