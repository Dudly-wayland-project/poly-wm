//! Scoped arrangement and incremental Space regressions with real xdg windows.

use super::regression::{load_programs, map_windows};
use super::*;
use crate::core::test_support::headless;

const COUNTED: &str = r#"
layout("counted", ctx => {
  const counts = ctx.state.counts ??= {};
  const count = counts[ctx.workspace.id] = (counts[ctx.workspace.id] ?? 0) + 1;
  const result = {};
  for (const window of ctx.windows) result[window.id] = {
    x: ctx.workspace.index * 10, y: count, w: 200 + count, h: 100
  };
  return result;
});
"#;

fn distribute(
    state: &mut State,
    ids: &[u64],
    count: usize,
    layout_name: &str,
) -> smithay::output::Output {
    let output = state.core.space.outputs().next().unwrap().clone();
    let layout = state.core.layout.outputs.get_mut(&output).unwrap();
    layout.workspaces = (0..count)
        .map(|index| {
            let mut workspace = Workspace::with_layout(layout_name.to_owned());
            workspace.tiled = ids.iter().skip(index).step_by(count).copied().collect();
            return workspace;
        })
        .collect();
    layout.active = 0;
    state.core.layout.animations.enable = false;
    return output;
}

fn target(state: &State, id: u64) -> Rectangle<i32, Logical> {
    return state
        .core
        .layout
        .pending_target(id)
        .unwrap_or(state.core.layout.windows[&id].target_rect);
}

fn stack(state: &State) -> Vec<u64> {
    return state
        .core
        .space
        .elements()
        .map(|window| {
            return state.core.layout.by_window(window).unwrap().id;
        })
        .collect();
}

pub(crate) fn second_output(state: &mut State) -> smithay::output::Output {
    use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
    let output = Output::new(
        "second".to_owned(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Poly".to_owned(),
            model: "Test".to_owned(),
            serial_number: "Test".to_owned(),
        },
    );
    output.change_current_state(
        Some(Mode {
            size: (1280, 720).into(),
            refresh: 60_000,
        }),
        Some(smithay::utils::Transform::Normal),
        None,
        Some((1920, 0).into()),
    );
    state.core.space.map_output(&output, (1920, 0));
    state.core.layout.ensure_output(&output);
    return output;
}

#[test]
fn layout_switch_arranges_only_its_workspace_and_keeps_other_pending_serials() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 6);
    let output = distribute(&mut state, &ids, 3, "counted");
    state.core.layout.programs = Some(load_programs(COUNTED));
    LayoutManager::relayout(&mut state);
    let before = ids
        .iter()
        .map(|id| return target(&state, *id))
        .collect::<Vec<_>>();
    let serial = state.core.layout.windows[&ids[1]]
        .pending
        .as_ref()
        .unwrap()
        .serial;
    let watcher = state.core.layout.pending_watcher_for(ids[1]).unwrap();
    LayoutManager::set_layout_on(&mut state, &output, Some(0), "counted").unwrap();
    for (index, id) in ids.iter().enumerate() {
        assert_eq!(
            target(&state, *id).loc.y,
            before[index].loc.y + i32::from(index % 3 == 0)
        );
    }
    assert_eq!(
        state.core.layout.windows[&ids[1]]
            .pending
            .as_ref()
            .unwrap()
            .serial,
        serial
    );
    assert!(!watcher.is_completed());
    assert!(state.core.layout.released.is_empty());
    assert_eq!(state.core.layout.pending_targets().len(), ids.len());
}

#[test]
fn native_local_operations_do_not_call_unaffected_scripts() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 4);
    let output = distribute(&mut state, &ids, 2, "counted");
    state.core.layout.programs = Some(load_programs(COUNTED));
    LayoutManager::set_layout_on(&mut state, &output, Some(0), "columns").unwrap();
    let before = target(&state, ids[1]);
    LayoutManager::set_layout_on(&mut state, &output, Some(0), "columns").unwrap();
    assert_eq!(target(&state, ids[1]), before);
    assert!(LayoutManager::minimize_window(&mut state, ids[0]));
    assert_eq!(target(&state, ids[1]), before);
    assert!(state.core.layout.pending_target(ids[0]).is_none());
}

#[test]
fn focus_changes_still_update_scripts_on_other_workspaces() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 4);
    distribute(&mut state, &ids, 2, "counted");
    state.core.layout.programs = Some(load_programs(COUNTED));
    LayoutManager::relayout(&mut state);
    let before = target(&state, ids[1]).loc.y;
    assert!(LayoutManager::focus_window_id(&mut state, ids[0]));
    assert_eq!(target(&state, ids[1]).loc.y, before + 1);
    // Focusing it again does not change any script input.
    assert!(LayoutManager::focus_window_id(&mut state, ids[0]));
    assert_eq!(target(&state, ids[1]).loc.y, before + 1);
}

#[test]
fn output_resize_and_cross_output_moves_keep_unaffected_workspaces_untouched() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 6);
    let first = distribute(&mut state, &ids, 3, "counted");
    let second = second_output(&mut state);
    state
        .core
        .layout
        .outputs
        .get_mut(&second)
        .unwrap()
        .ws_mut()
        .layout = "counted".to_owned();
    state.core.layout.programs = Some(load_programs(COUNTED));
    let window = state.core.layout.windows[&ids[0]].window.clone();
    LayoutManager::assign_output(&mut state, &window, second.clone());
    LayoutManager::relayout_dirty(&mut state);
    let before = ids
        .iter()
        .map(|id| return target(&state, *id))
        .collect::<Vec<_>>();
    LayoutManager::relayout_output(&mut state, &second);
    assert_eq!(target(&state, ids[0]).loc.y, before[0].loc.y + 1);
    for index in 1..ids.len() {
        assert_eq!(target(&state, ids[index]), before[index]);
    }
    LayoutManager::assign_output(&mut state, &window, first.clone());
    LayoutManager::relayout_dirty(&mut state);
    assert_eq!(target(&state, ids[3]).loc.y, before[3].loc.y + 1);
    assert_eq!(target(&state, ids[1]), before[1]);
    assert_eq!(state.core.layout.workspace_of(ids[0]), Some((first, 0)));
    assert!(state.core.layout.outputs[&second].ws().tiled.is_empty());
}

#[test]
fn full_relayout_reaches_every_workspace_and_removed_outputs_migrate_once() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 3);
    let first = distribute(&mut state, &ids, 2, "counted");
    let second = second_output(&mut state);
    let window = state.core.layout.windows[&ids[0]].window.clone();
    LayoutManager::assign_output(&mut state, &window, second.clone());
    state
        .core
        .layout
        .outputs
        .get_mut(&second)
        .unwrap()
        .ws_mut()
        .layout = "counted".to_owned();
    state.core.layout.programs = Some(load_programs(COUNTED));
    LayoutManager::relayout(&mut state);
    let before = ids
        .iter()
        .map(|id| return target(&state, *id).loc.y)
        .collect::<Vec<_>>();
    LayoutManager::relayout(&mut state);
    for (index, id) in ids.iter().enumerate() {
        assert_eq!(target(&state, *id).loc.y, before[index] + 1);
    }
    let stable_id = state.core.layout.outputs[&second].ws().id;
    state.core.space.unmap_output(&second);
    LayoutManager::relayout_dirty(&mut state);
    assert!(state.core.layout.outputs[&second].ws().tiled.is_empty());
    assert_eq!(state.core.layout.outputs[&second].ws().id, stable_id);
    assert_eq!(
        state.core.layout.workspace_of(ids[0]),
        Some((first.clone(), 0))
    );
    LayoutManager::relayout_dirty(&mut state);
    assert_eq!(
        state.core.layout.outputs[&first]
            .ws()
            .tiled
            .iter()
            .filter(|id| return **id == ids[0])
            .count(),
        1
    );
    assert_eq!(stack(&state).len(), ids.len());
    state.core.space.map_output(&second, (1920, 0));
    LayoutManager::relayout_output(&mut state, &second);
    assert_eq!(state.core.layout.outputs[&second].ws().id, stable_id);
    assert!(state.core.layout.outputs[&second].ws().tiled.is_empty());
    assert_eq!(stack(&state).len(), ids.len());
}

#[test]
fn removal_and_fullscreen_invalidate_only_the_owning_workspace() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 6);
    distribute(&mut state, &ids, 3, "counted");
    state.core.layout.programs = Some(load_programs(COUNTED));
    LayoutManager::relayout(&mut state);
    let before = target(&state, ids[1]);
    let root = state.core.layout.windows[&ids[0]].root.clone();
    LayoutManager::set_fullscreen_for_root(&mut state, &root, Some(FullscreenMode::Fullscreen));
    assert_eq!(target(&state, ids[3]).loc.y, 2);
    assert_eq!(target(&state, ids[1]), before);
    LayoutManager::remove_window(&mut state, &root);
    LayoutManager::relayout_dirty(&mut state);
    assert_eq!(target(&state, ids[3]).loc.y, 3);
    assert_eq!(target(&state, ids[1]), before);
    assert!(state.core.layout.pending_target(ids[0]).is_none());
}

#[test]
fn action_relayout_is_local_but_explicit_script_relayout_remains_global() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 3);
    distribute(&mut state, &ids, 3, "actions");
    state.core.layout.programs = Some(load_programs(
        r#"
layout("actions", {
  arrange(ctx) {
    const counts = ctx.state.counts ??= {};
    const count = counts[ctx.workspace.id] = (counts[ctx.workspace.id] ?? 0) + 1;
    const result = {};
    for (const window of ctx.windows) result[window.id] = {x: 0, y: count, w: 200, h: 100};
    return result;
  },
  actions: {
    local() { return {relayout: true}; },
    global(ctx) { ctx.relayout(); },
  },
});
"#,
    ));
    LayoutManager::relayout(&mut state);
    LayoutManager::run_layout_action(&mut state, "local", &[]);
    assert_eq!(target(&state, ids[0]).loc.y, 2);
    assert_eq!(target(&state, ids[1]).loc.y, 1);
    LayoutManager::run_layout_action(&mut state, "global", &[]);
    assert_eq!(target(&state, ids[0]).loc.y, 3);
    assert_eq!(target(&state, ids[1]).loc.y, 2);
    assert_eq!(target(&state, ids[2]).loc.y, 2);
}

#[test]
fn cancelling_a_cross_output_drag_reflows_both_memberships() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 4);
    let first = distribute(&mut state, &ids, 2, "counted");
    let second = second_output(&mut state);
    state
        .core
        .layout
        .outputs
        .get_mut(&second)
        .unwrap()
        .ws_mut()
        .layout = "counted".to_owned();
    state.core.layout.programs = Some(load_programs(COUNTED));
    LayoutManager::relayout(&mut state);
    let window = state.core.layout.windows[&ids[0]].window.clone();
    let slot = LayoutManager::tiled_slot(&state, &window).unwrap();
    let untouched = target(&state, ids[1]);
    LayoutManager::assign_output(&mut state, &window, second.clone());
    LayoutManager::relayout_dirty(&mut state);
    LayoutManager::restore_tiled_slot(&mut state, &window, &slot);
    assert_eq!(
        state.core.layout.workspace_of(ids[0]),
        Some((first.clone(), 0))
    );
    assert_eq!(
        state.core.layout.outputs[&first].ws().tiled,
        vec![ids[0], ids[2]]
    );
    assert!(state.core.layout.outputs[&second].ws().tiled.is_empty());
    assert_eq!(target(&state, ids[1]), untouched);
}

#[test]
fn moving_a_window_reflows_both_workspaces_even_when_focus_is_unchanged() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 6);
    let output = distribute(&mut state, &ids, 3, "counted");
    state.core.layout.programs = Some(load_programs(COUNTED));
    LayoutManager::focus_window_id(&mut state, ids[0]);
    let before = ids
        .iter()
        .map(|id| return target(&state, *id).loc.y)
        .collect::<Vec<_>>();
    LayoutManager::move_window_to_workspace(&mut state, 2);
    assert_eq!(state.core.layout.workspace_of(ids[0]), Some((output, 1)));
    assert_eq!(target(&state, ids[3]).loc.y, before[3] + 1);
    assert_eq!(target(&state, ids[1]).loc.y, before[1] + 1);
    assert_eq!(target(&state, ids[2]).loc.y, before[2]);
}

#[test]
fn swapping_workspaces_updates_script_indices_but_preserves_stable_ids() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 3);
    let output = distribute(&mut state, &ids, 3, "counted");
    state.core.layout.programs = Some(load_programs(COUNTED));
    LayoutManager::focus_window_id(&mut state, ids[0]);
    let stable_id = state.core.layout.outputs[&output].workspaces[0].id;
    let before = target(&state, ids[2]);
    LayoutManager::move_workspace(&mut state, 1);
    assert_eq!(
        state.core.layout.outputs[&output].workspaces[1].id,
        stable_id
    );
    assert_eq!(target(&state, ids[0]).loc.x, 20);
    assert_eq!(target(&state, ids[1]).loc.x, 10);
    assert_eq!(target(&state, ids[2]), before);
}

#[test]
fn unchanged_space_sync_performs_no_native_operations_and_move_preserves_order() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 8);
    let now = Instant::now();
    super::super::space::sync_space_at(&mut state, now);
    assert_eq!(super::super::space::sync_space_at(&mut state, now), 0);
    let before = stack(&state);
    state
        .core
        .layout
        .windows
        .get_mut(&ids[3])
        .unwrap()
        .target_rect
        .loc
        .x += 11;
    assert_eq!(super::super::space::sync_space_at(&mut state, now), 1);
    assert_eq!(stack(&state), before);
    let managed = &state.core.layout.windows[&ids[3]];
    assert_eq!(
        state.core.space.element_location(&managed.window),
        Some(managed.rect_at(now).loc)
    );
}

#[test]
fn stack_changes_are_repaired_once_and_do_not_change_activation() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 4);
    let output = state.core.space.outputs().next().unwrap().clone();
    sync_space(&mut state);
    let window = state.core.layout.windows[&ids[0]].window.clone();
    window.set_activated(true);
    // A mapped window can be raised externally; compare actual Space order,
    // rather than assuming a previous sync still owns the stack.
    state.core.space.raise_element(&window, false);
    assert_eq!(sync_space(&mut state), 1);
    assert_eq!(stack(&state), ids);
    assert!(window.toplevel().unwrap().with_pending_state(|pending| {
        return pending.states.contains(ToplevelState::Activated);
    }));
    state
        .core
        .layout
        .outputs
        .get_mut(&output)
        .unwrap()
        .ws_mut()
        .tiled
        .reverse();
    assert_eq!(sync_space(&mut state), ids.len() - 1);
    assert_eq!(stack(&state), ids.iter().rev().copied().collect::<Vec<_>>());
    assert_eq!(sync_space(&mut state), 0);
}

#[test]
fn every_small_stack_permutation_converges_and_then_requires_no_operations() {
    fn permutations(ids: &mut [u64], index: usize, output: &mut Vec<Vec<u64>>) {
        if index == ids.len() {
            output.push(ids.to_vec());
            return;
        }
        for next in index..ids.len() {
            ids.swap(index, next);
            permutations(ids, index + 1, output);
            ids.swap(index, next);
        }
    }
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, mut ids) = map_windows(&mut display, &mut state, 5);
    let output = state.core.space.outputs().next().unwrap().clone();
    let mut orders = Vec::new();
    permutations(&mut ids, 0, &mut orders);
    for order in orders {
        state
            .core
            .layout
            .outputs
            .get_mut(&output)
            .unwrap()
            .ws_mut()
            .tiled = order.clone();
        sync_space(&mut state);
        assert_eq!(stack(&state), order);
        assert_eq!(sync_space(&mut state), 0);
    }
}

#[test]
fn unmanaged_elements_stay_below_managed_windows_without_repeated_raises() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 4);
    let output = state.core.space.outputs().next().unwrap().clone();
    let windows = ids
        .iter()
        .map(|id| return state.core.layout.windows[id].window.clone())
        .collect::<Vec<_>>();
    let root = state.core.layout.windows[&ids[1]].root.clone();
    LayoutManager::remove_window(&mut state, &root);
    // Removal can precede the lifecycle's Space cleanup. Preserve the original
    // policy of keeping that element below every remaining managed window.
    sync_space(&mut state);
    assert_eq!(
        state.core.space.elements().cloned().collect::<Vec<_>>(),
        vec![
            windows[1].clone(),
            windows[0].clone(),
            windows[2].clone(),
            windows[3].clone()
        ]
    );
    assert_eq!(sync_space(&mut state), 0);
    state
        .core
        .layout
        .outputs
        .get_mut(&output)
        .unwrap()
        .ws_mut()
        .tiled
        .reverse();
    sync_space(&mut state);
    assert_eq!(
        state.core.space.elements().cloned().collect::<Vec<_>>(),
        vec![
            windows[1].clone(),
            windows[3].clone(),
            windows[2].clone(),
            windows[0].clone()
        ]
    );
    assert_eq!(sync_space(&mut state), 0);
    state.core.space.unmap_elem(&windows[2]);
    sync_space(&mut state);
    assert_eq!(
        state.core.space.elements().cloned().collect::<Vec<_>>(),
        vec![
            windows[1].clone(),
            windows[3].clone(),
            windows[2].clone(),
            windows[0].clone()
        ]
    );
    assert_eq!(sync_space(&mut state), 0);
}

#[test]
fn minimize_restore_and_fullscreen_preserve_mapping_and_layer_order() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 4);
    let output = state.core.space.outputs().next().unwrap().clone();
    let layout = state.core.layout.outputs.get_mut(&output).unwrap();
    layout.ws_mut().tiled.retain(|id| return *id != ids[1]);
    layout.ws_mut().floating.push(ids[1]);
    state
        .core
        .layout
        .windows
        .get_mut(&ids[1])
        .unwrap()
        .layout_managed = false;
    state
        .core
        .layout
        .windows
        .get_mut(&ids[0])
        .unwrap()
        .fullscreen = Some(FullscreenMode::Fullscreen);
    sync_space(&mut state);
    assert_eq!(stack(&state), vec![ids[2], ids[3], ids[1], ids[0]]);
    state
        .core
        .layout
        .windows
        .get_mut(&ids[1])
        .unwrap()
        .minimized = true;
    assert_eq!(sync_space(&mut state), 1);
    assert_eq!(stack(&state), vec![ids[2], ids[3], ids[0]]);
    state
        .core
        .layout
        .windows
        .get_mut(&ids[1])
        .unwrap()
        .minimized = false;
    assert_eq!(sync_space(&mut state), 2);
    assert_eq!(stack(&state), vec![ids[2], ids[3], ids[1], ids[0]]);
    assert_eq!(sync_space(&mut state), 0);
}

#[test]
fn sliding_workspaces_only_relocate_windows_and_finish_at_exact_targets() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 4);
    let output = distribute(&mut state, &ids, 2, "columns");
    let now = Instant::now();
    let layout = state.core.layout.outputs.get_mut(&output).unwrap();
    layout.active = 1;
    layout.switch = Some(WorkspaceSwitch {
        from: 0.0,
        to: 1.0,
        started: now,
        spec: AnimationSpec {
            duration: Duration::from_millis(100),
            curve: poly_config::AnimationCurve::Linear,
        },
    });
    super::super::space::sync_space_at(&mut state, now);
    let before = stack(&state);
    assert_eq!(
        super::super::space::sync_space_at(&mut state, now + Duration::from_millis(50)),
        ids.len()
    );
    assert_eq!(stack(&state), before);
    let end = now + Duration::from_millis(100);
    assert_eq!(
        super::super::space::sync_space_at(&mut state, end),
        ids.len()
    );
    let area = state.core.space.output_geometry(&output).unwrap();
    let view = state.core.layout.view(&output, area, end);
    for placed in state
        .core
        .layout
        .windows_on_output(&output, &view, end, &state.core.space)
    {
        assert_eq!(
            state.core.space.element_location(&placed.managed.window),
            Some(placed.rect.loc)
        );
    }
    assert_eq!(super::super::space::sync_space_at(&mut state, end), 0);
}

#[test]
fn cursor_motion_queues_only_the_outputs_under_the_pointer() {
    use crate::core::input::queue_cursor_redraw_for_test;

    let (_event_loop, _display, mut state) = headless();
    let first = state.core.space.outputs().next().unwrap().clone();
    let second = second_output(&mut state);
    let first_geometry = state.core.space.output_geometry(&first).unwrap();
    let second_geometry = state.core.space.output_geometry(&second).unwrap();
    let inside_first = Point::<f64, Logical>::from((
        first_geometry.loc.x as f64 + 10.0,
        first_geometry.loc.y as f64 + 10.0,
    ));
    let inside_second = Point::<f64, Logical>::from((
        second_geometry.loc.x as f64 + 10.0,
        second_geometry.loc.y as f64 + 10.0,
    ));

    fn queued(state: &mut State, output: &smithay::output::Output) -> bool {
        return state.core.output_state(output).redraw_state.is_queued();
    }

    fn idle(state: &mut State, output: &smithay::output::Output) {
        state.core.output_state(output).redraw_state = Default::default();
    }

    // Inside one output: only that output repaints.
    queue_cursor_redraw_for_test(&mut state, inside_first, inside_first, true);
    assert!(queued(&mut state, &first));
    assert!(!queued(&mut state, &second));

    // Crossing into the other output repaints both: the cursor has to be
    // erased where it was and drawn where it is.
    idle(&mut state, &first);
    queue_cursor_redraw_for_test(&mut state, inside_first, inside_second, false);
    assert!(queued(&mut state, &first));
    assert!(queued(&mut state, &second));

    // A cursor that changed shape at the same position still repaints.
    idle(&mut state, &first);
    queue_cursor_redraw_for_test(&mut state, inside_first, inside_first, true);
    assert!(queued(&mut state, &first));

    // No movement and no shape change: nothing to do.
    idle(&mut state, &first);
    idle(&mut state, &second);
    queue_cursor_redraw_for_test(&mut state, inside_first, inside_first, false);
    assert!(!queued(&mut state, &first));
    assert!(!queued(&mut state, &second));
}

#[test]
fn remembered_placements_reuse_the_renderer_at_any_instant_when_static() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 3);
    let output = state.core.space.outputs().next().unwrap().clone();
    let now = Instant::now();
    super::super::space::remember_placements(&mut state, now);

    let area = state.core.space.output_geometry(&output).unwrap();
    let view = state.core.layout.view(&output, area, now);
    let direct = state
        .core
        .layout
        .windows_on_output(&output, &view, now, &state.core.space);
    let reused = state
        .core
        .layout
        .placed_windows(&output, &view, now, &state.core.space);

    // Same windows, same order, same rectangles and alpha: the renderer must
    // not be able to tell the two apart.
    let summary = |placed: &[PlacedWindow<'_>]| {
        return placed
            .iter()
            .map(|placed| return (placed.managed.id, placed.rect, placed.card, placed.alpha))
            .collect::<Vec<_>>();
    };
    assert_eq!(summary(&direct), summary(&reused));
    assert_eq!(reused.len(), ids.len());

    // No animation is running at this point, so the placement list is static
    // and stays valid at a later instant without recomputing it.
    let later = now + Duration::from_millis(16);
    let later_view = state.core.layout.view(&output, area, later);
    let direct =
        state
            .core
            .layout
            .windows_on_output(&output, &later_view, later, &state.core.space);
    let reused = state
        .core
        .layout
        .placed_windows(&output, &later_view, later, &state.core.space);
    assert_eq!(summary(&direct), summary(&reused));
}

#[test]
fn remembered_placements_reuse_static_lists_across_times() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, _ids) = map_windows(&mut display, &mut state, 3);
    let now = Instant::now();
    // Nothing is remembered yet: the sync projects the layout itself, and a
    // second one at the same instant finds everything in place.
    super::super::space::sync_space_at(&mut state, now);
    assert_eq!(super::super::space::sync_space_at(&mut state, now), 0);

    let output = state.core.space.outputs().next().unwrap().clone();
    super::super::space::remember(&mut state, &output, now);
    assert!(state.core.layout.placement_cache.contains_key(&output));

    // A sync at the remembered instant reuses the cache and is a no-op.
    assert_eq!(super::super::space::sync_space_at(&mut state, now), 0);

    // A static placement list stays valid at a different instant; the cache
    // entry is still consulted rather than discarded.
    let later = now + Duration::from_millis(100);
    assert_eq!(super::super::space::sync_space_at(&mut state, later), 0);
    assert!(state.core.layout.placement_cache.contains_key(&output));
}

#[test]
fn animated_placements_are_not_reused_at_another_instant() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 1);
    let output = state.core.space.outputs().next().unwrap().clone();
    let now = Instant::now();
    let from = state.core.layout.windows[&ids[0]].rect_at(now);
    state
        .core
        .layout
        .windows
        .get_mut(&ids[0])
        .unwrap()
        .animation = Some(Animation {
        movement: Some(AxisAnimation {
            from: from.loc,
            to: from.loc + Point::from((100, 0)),
            started: now,
            spec: poly_config::AnimationSpec {
                duration: Duration::from_millis(200),
                curve: poly_config::AnimationCurve::Linear,
            },
        }),
        resize: None,
    });
    super::super::space::remember(&mut state, &output, now);
    let cache = state.core.layout.placement_cache.get(&output).unwrap();
    assert!(
        cache.animated,
        "a running animation must mark the list animated"
    );

    // At the remembered instant the renderer reuses the list.
    let area = state.core.space.output_geometry(&output).unwrap();
    let view = state.core.layout.view(&output, area, now);
    let reused = state
        .core
        .layout
        .placed_windows(&output, &view, now, &state.core.space);
    assert_eq!(reused[0].rect, from);

    // At another instant the stale animated placement must not be served.
    let later = now + Duration::from_millis(100);
    let later_view = state.core.layout.view(&output, area, later);
    let direct =
        state
            .core
            .layout
            .windows_on_output(&output, &later_view, later, &state.core.space);
    let fresh = state
        .core
        .layout
        .placed_windows(&output, &later_view, later, &state.core.space);
    assert_ne!(direct[0].rect, from, "the animation should have advanced");
    assert_eq!(fresh[0].rect, direct[0].rect);
    assert_eq!(fresh[0].alpha, direct[0].alpha);
}

#[test]
fn pinning_frame_times_freezes_one_instant_per_output() {
    let (_event_loop, _display, mut state) = headless();
    let first = state.core.space.outputs().next().unwrap().clone();
    let second = second_output(&mut state);

    // Put the outputs on different VBlank grids by giving the second a
    // different refresh rate, so the next presentation time differs.
    second.change_current_state(
        Some(smithay::output::Mode {
            size: (1280, 720).into(),
            refresh: 30_000,
        }),
        None,
        None,
        None,
    );
    // Establish each output's refresh interval first; changing the interval
    // clears the VBlank grid, so the presentations must come after it.
    let _ = state.core.frame_time(&first);
    let _ = state.core.frame_time(&second);
    let base = Instant::now();
    state
        .core
        .frame_presented(&first, base - Duration::from_millis(100));
    state
        .core
        .frame_presented(&second, base - Duration::from_millis(100));

    state.core.pin_frame_times();
    let first_time = state.core.frame_time(&first);
    let second_time = state.core.frame_time(&second);
    let first_again = state.core.frame_time(&first);
    let second_again = state.core.frame_time(&second);
    assert_eq!(first_time, first_again, "the pinned time must not move");
    assert_eq!(second_time, second_again, "the pinned time must not move");
    assert_eq!(
        state.core.output_animation_time(&first),
        first_time,
        "read-only hit testing sees the pinned time"
    );
    assert_ne!(
        first_time, second_time,
        "multi-output frames keep their own VBlank grid"
    );

    // After clearing, the latest sample stays readable and the next frame
    // still uses a consistent stored value.
    state.core.clear_frame_times();
    assert_eq!(state.core.output_animation_time(&first), first_time);
    assert_eq!(state.core.output_animation_time(&second), second_time);
}

#[test]
fn shader_time_follows_the_frozen_frame_clock() {
    let (_event_loop, _display, state) = headless();
    let frozen = state.core.start_time + Duration::from_millis(500);
    let later = frozen + Duration::from_millis(16);
    assert_eq!(state.core.animation_seconds_at(frozen), 0.5);
    assert_eq!(
        state.core.animation_duration_at(frozen),
        Duration::from_millis(500)
    );
    assert_eq!(state.core.animation_seconds_at(later), 0.516);
    // A time before startup saturates at zero rather than underflowing.
    assert_eq!(
        state
            .core
            .animation_seconds_at(state.core.start_time - Duration::from_secs(1)),
        0.0
    );
}

#[test]
fn hit_testing_skips_windows_whose_extent_misses_the_point() {
    use crate::core::titlebar::input::window_at;

    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 1);
    let now = Instant::now();
    super::super::space::remember_placements(&mut state, now);
    super::super::space::sync_space_at(&mut state, now);

    let id = ids[0];
    let window = state.core.layout.windows[&id].window.clone();
    let origin = state.core.space.element_location(&window).unwrap();
    let rect = state.core.layout.windows[&id].rect_at(now);
    let bounds = state.core.layout.bounds_of(id).expect("a mapped window");

    // The recorded box always covers where Space put the window, which is what
    // the prefilter relies on.
    assert!(bounds.contains(origin));
    assert!(bounds.size.w > 0 && bounds.size.h > 0);

    // The prefilter keys on the window, not on test buffers: a point far
    // outside every recorded box is skipped instead of walking the tree.
    let far = (rect.loc + Point::from((-5000, -5000))).to_f64();
    assert!(!bounds.to_f64().contains(far));
    assert!(window_at(&state.core, far).is_none());
}

#[test]
fn animation_drives_only_the_output_that_animates() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 1);
    let first = state.core.space.outputs().next().unwrap().clone();
    let second = second_output(&mut state);

    // Nothing animating: neither output asks for a continuation frame.
    assert!(!state.core.layout.output_animating_now(&first));
    assert!(!state.core.layout.output_animating_now(&second));

    // A geometry animation on the first output's window, starting now.
    let now = Instant::now();
    let from = state.core.layout.windows[&ids[0]].rect_at(now);
    state
        .core
        .layout
        .windows
        .get_mut(&ids[0])
        .unwrap()
        .animation = Some(Animation {
        movement: Some(AxisAnimation {
            from: from.loc,
            to: from.loc + Point::from((100, 0)),
            started: now,
            spec: poly_config::AnimationSpec {
                duration: Duration::from_millis(200),
                curve: poly_config::AnimationCurve::Linear,
            },
        }),
        resize: None,
    });
    #[allow(clippy::mutable_key_type)]
    let mut animating = std::collections::HashSet::new();
    animating.insert(first.clone());
    *state
        .core
        .layout
        .animating_outputs
        .write()
        .unwrap_or_else(|err| return err.into_inner()) = animating;
    assert!(state.core.layout.output_animating_now(&first));
    assert!(!state.core.layout.output_animating_now(&second));
}

#[test]
fn retargeting_resize_keeps_running_movement_animation() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 1);
    let id = ids[0];
    state.core.layout.animations.enable = true;
    state.core.layout.animations.slowdown = 1.0;
    state.core.layout.animations.window_movement.duration = Some(200);
    state.core.layout.animations.window_movement.curve = Some(poly_config::AnimationCurve::Linear);
    state.core.layout.animations.window_resize.duration = Some(100);
    state.core.layout.animations.window_resize.curve = Some(poly_config::AnimationCurve::Linear);

    let start = state.core.layout.windows[&id].target_rect;
    let t0 = Instant::now();
    let first = Rectangle::new(
        start.loc + Point::from((200, 0)),
        Size::from((start.size.w + 200, start.size.h)),
    );
    apply_targets(&mut state, HashMap::from([(id, first)]), Some(t0));

    let t1 = t0 + Duration::from_millis(100);
    let before = state.core.layout.windows[&id].rect_at(t1);
    assert_eq!(before.loc, Point::from((start.loc.x + 100, start.loc.y)));
    assert_eq!(before.size, first.size);

    // A reflow that only changes the size retargets the resize axis; the
    // already-running movement to the same destination keeps its start.
    let second = Rectangle::new(first.loc, Size::from((first.size.w + 100, first.size.h)));
    apply_targets(&mut state, HashMap::from([(id, second)]), Some(t1));

    let animation = state
        .core
        .layout
        .windows
        .get(&id)
        .unwrap()
        .animation
        .as_ref()
        .expect("still animating");
    let movement = animation.movement.as_ref().expect("movement preserved");
    assert_eq!(movement.from, start.loc);
    assert_eq!(movement.to, second.loc);
    assert_eq!(movement.started, t0, "movement must not restart");
    let resize = animation.resize.as_ref().expect("resize retargeted");
    assert_eq!(resize.from, before.size);
    assert_eq!(resize.to, second.size);
    assert_eq!(resize.started, t1);

    let later = t1 + Duration::from_millis(100);
    let rect = state.core.layout.windows[&id].rect_at(later);
    assert_eq!(rect.loc, second.loc);
    assert_eq!(rect.size, second.size);
}

#[test]
fn retargeting_movement_keeps_running_resize_animation() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 1);
    let id = ids[0];
    state.core.layout.animations.enable = true;
    state.core.layout.animations.slowdown = 1.0;
    state.core.layout.animations.window_movement.duration = Some(100);
    state.core.layout.animations.window_movement.curve = Some(poly_config::AnimationCurve::Linear);
    state.core.layout.animations.window_resize.duration = Some(200);
    state.core.layout.animations.window_resize.curve = Some(poly_config::AnimationCurve::Linear);

    let start = state.core.layout.windows[&id].target_rect;
    let t0 = Instant::now();
    let first = Rectangle::new(
        start.loc + Point::from((200, 0)),
        Size::from((start.size.w + 200, start.size.h)),
    );
    apply_targets(&mut state, HashMap::from([(id, first)]), Some(t0));

    let t1 = t0 + Duration::from_millis(100);
    let before = state.core.layout.windows[&id].rect_at(t1);
    assert_eq!(before.loc, first.loc);
    assert_eq!(before.size, Size::from((first.size.w - 100, first.size.h)));

    // A reflow that only moves the target retargets movement from the current
    // position and leaves the running resize untouched.
    let second = Rectangle::new(first.loc + Point::from((50, 0)), first.size);
    apply_targets(&mut state, HashMap::from([(id, second)]), Some(t1));

    let animation = state
        .core
        .layout
        .windows
        .get(&id)
        .unwrap()
        .animation
        .as_ref()
        .expect("still animating");
    let resize = animation.resize.as_ref().expect("resize preserved");
    assert_eq!(resize.from, start.size);
    assert_eq!(resize.to, second.size);
    assert_eq!(resize.started, t0, "resize must not restart");
    let movement = animation.movement.as_ref().expect("movement retargeted");
    assert_eq!(movement.from, before.loc);
    assert_eq!(movement.to, second.loc);
    assert_eq!(movement.started, t1);

    let later = t1 + Duration::from_millis(100);
    let rect = state.core.layout.windows[&id].rect_at(later);
    assert_eq!(rect.loc, second.loc);
    assert_eq!(rect.size, first.size);
}

#[test]
fn layout_change_queues_only_the_affected_output() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 2);
    let first = state.core.space.outputs().next().unwrap().clone();
    let second = second_output(&mut state);
    state.core.layout.animations.enable = false;
    let moved = state.core.layout.windows[&ids[1]].window.clone();
    LayoutManager::assign_output(&mut state, &moved, second.clone());
    LayoutManager::relayout(&mut state);

    fn idle(state: &mut State, output: &smithay::output::Output) {
        state.core.output_state(output).redraw_state = Default::default();
    }
    fn queued(state: &mut State, output: &smithay::output::Output) -> bool {
        return state.core.output_state(output).redraw_state.is_queued();
    }

    idle(&mut state, &first);
    idle(&mut state, &second);

    let target = state.core.layout.windows[&ids[0]].target_rect;
    let moved_target = Rectangle::new(target.loc + Point::from((10, 0)), target.size);
    apply_targets(
        &mut state,
        HashMap::from([(ids[0], moved_target)]),
        Some(Instant::now()),
    );
    assert!(queued(&mut state, &first));
    assert!(
        !queued(&mut state, &second),
        "the output whose window did not change keeps its frame"
    );
}

#[test]
fn focus_change_queues_the_previous_and_new_outputs() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 2);
    let first = state.core.space.outputs().next().unwrap().clone();
    let second = second_output(&mut state);
    let moved = state.core.layout.windows[&ids[1]].window.clone();
    LayoutManager::assign_output(&mut state, &moved, second.clone());
    LayoutManager::relayout(&mut state);

    fn idle(state: &mut State, output: &smithay::output::Output) {
        state.core.output_state(output).redraw_state = Default::default();
    }
    fn queued(state: &mut State, output: &smithay::output::Output) -> bool {
        return state.core.output_state(output).redraw_state.is_queued();
    }

    // Focus the first window (on the first output).
    let window = state.core.layout.windows[&ids[0]].window.clone();
    crate::core::window::focus_window(&mut state, &window, None, SERIAL_COUNTER.next_serial());
    assert!(queued(&mut state, &first));

    // Moving focus to the second output repaints both: the old window's active
    // state has to clear and the new window's has to appear.
    idle(&mut state, &first);
    idle(&mut state, &second);
    crate::core::window::focus_window(&mut state, &moved, None, SERIAL_COUNTER.next_serial());
    assert!(queued(&mut state, &first));
    assert!(queued(&mut state, &second));

    // Refocusing a window that is already focused only repaints its output.
    idle(&mut state, &first);
    idle(&mut state, &second);
    crate::core::window::focus_window(&mut state, &moved, None, SERIAL_COUNTER.next_serial());
    assert!(!queued(&mut state, &first));
    assert!(queued(&mut state, &second));
}
