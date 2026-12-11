//! Floating-layout membership, geometry, interactions and lifecycle regressions.

use super::incremental::second_output;
use super::regression::{load_programs, map_windows};
use super::*;
use crate::core::test_support::{headless, mapped_window};

const FREE: &str = r#"layout("free", {kind: "floating", arrange: ctx => ({})});"#;

#[test]
fn documented_free_layout_cascades_once_then_preserves_manual_geometry() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 3);
    let output = select(
        &mut state,
        include_str!("../../../../docs/examples/floating.js"),
        "free",
    );
    let area = LayoutManager::layout_area(&state, &output).unwrap();
    for id in &ids {
        let window = state.core.layout.windows[id].window.clone();
        LayoutManager::move_floating(&mut state, &window, super::area(100, 100, 300, 200));
    }
    LayoutManager::run_layout_action(&mut state, "cascade", &[]);
    for (index, id) in ids.iter().enumerate() {
        let offset = i32::try_from(index).unwrap() * 32;
        assert_eq!(
            target(&state, *id),
            super::area(area.loc.x + offset, area.loc.y + offset, 300, 200)
        );
    }
    let window = state.core.layout.windows[&ids[0]].window.clone();
    let chosen = super::area(101, 123, 300, 200);
    LayoutManager::move_floating(&mut state, &window, chosen);
    LayoutManager::relayout(&mut state);
    assert_eq!(target(&state, ids[0]), chosen);
    assert_eq!(sync_space(&mut state), 0);
}

fn select(state: &mut State, source: &str, name: &str) -> smithay::output::Output {
    state.core.layout.programs = Some(load_programs(source));
    state.core.layout.animations.enable = false;
    let output = state.core.space.outputs().next().unwrap().clone();
    LayoutManager::set_layout_on(state, &output, None, name).unwrap();
    return output;
}

fn target(state: &State, id: u64) -> Rectangle<i32, Logical> {
    return state
        .core
        .layout
        .pending
        .as_ref()
        .and_then(|pending| return pending.targets.get(&id))
        .copied()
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

#[test]
fn partial_floating_results_keep_omitted_geometry_and_ignore_detached_windows() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 3);
    let output = select(&mut state, FREE, "free");
    let kept = area(60, 70, 400, 300);
    let detached = area(90, 100, 240, 180);
    for (id, rect) in [(ids[1], kept), (ids[2], detached)] {
        let window = state.core.layout.windows[&id].window.clone();
        LayoutManager::move_floating(&mut state, &window, rect);
    }
    LayoutManager::focus_window_id(&mut state, ids[2]);
    LayoutManager::toggle_floating(&mut state);
    let source = format!(
        r#"layout("partial", {{kind: "floating", arrange: ctx => ({{
        [ctx.windows[0].id]: {{x:17,y:29,w:321,h:234}},
        [{}]: {{x:0,y:0,w:999,h:999}}
    }})}});"#,
        ids[2]
    );
    select(&mut state, &source, "partial");
    assert_eq!(target(&state, ids[0]), area(17, 29, 321, 234));
    assert_eq!(target(&state, ids[1]), kept);
    assert_eq!(target(&state, ids[2]), detached);
    assert_eq!(state.core.layout.outputs[&output].ws().tiled, ids[..2]);
    assert_eq!(
        state.core.layout.outputs[&output].ws().floating,
        vec![ids[2]]
    );
    assert!(state.core.layout.windows[&ids[1]].layout_managed);
    assert!(!state.core.layout.windows[&ids[1]].is_tiled());
    assert!(state.core.layout.warned.is_empty());
}

#[test]
fn floating_exceptions_and_timeouts_keep_geometry_instead_of_columns() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 2);
    select(&mut state, FREE, "free");
    let rects = [area(41, 53, 300, 200), area(251, 73, 350, 250)];
    for (id, rect) in ids.iter().zip(rects) {
        let window = state.core.layout.windows[id].window.clone();
        LayoutManager::move_floating(&mut state, &window, rect);
    }
    for body in ["throw Error('expected');", "while (true) {}"] {
        select(
            &mut state,
            &format!(r#"layout("bad", {{kind:"floating", arrange(ctx) {{ {body} }} }});"#),
            "bad",
        );
        assert_eq!(target(&state, ids[0]), rects[0]);
        assert_eq!(target(&state, ids[1]), rects[1]);
        assert!(state.core.layout.windows[&ids[0]].layout_managed);
        assert!(!state.core.layout.windows[&ids[0]].is_tiled());
    }
}

#[test]
fn category_round_trips_preserve_order_minimized_members_and_float_memory() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 4);
    let output = select(&mut state, FREE, "free");
    let remembered = area(61, 79, 333, 222);
    let window = state.core.layout.windows[&ids[0]].window.clone();
    LayoutManager::move_floating(&mut state, &window, remembered);
    LayoutManager::focus_window_id(&mut state, ids[3]);
    LayoutManager::toggle_floating(&mut state);
    LayoutManager::minimize_window(&mut state, ids[2]);
    for _ in 0..2 {
        LayoutManager::set_layout_on(&mut state, &output, None, "columns").unwrap();
        assert!(state.core.layout.windows[&ids[2]].is_tiled());
        assert!(!state.core.layout.windows[&ids[3]].is_tiled());
        assert_eq!(state.core.layout.windows[&ids[0]].floating_rect, remembered);
        LayoutManager::set_layout_on(&mut state, &output, None, "free").unwrap();
        assert!(!state.core.layout.windows[&ids[2]].is_tiled());
        assert_eq!(target(&state, ids[0]), remembered);
        assert_eq!(state.core.layout.outputs[&output].ws().tiled, ids[..3]);
        assert_eq!(
            state.core.layout.outputs[&output].ws().floating,
            vec![ids[3]]
        );
    }
    LayoutManager::restore_window(&mut state, ids[2]);
    assert!(!state.core.layout.windows[&ids[2]].minimized);
    assert!(!state.core.layout.windows[&ids[2]].is_tiled());
}

#[test]
fn free_move_owns_geometry_during_script_reflows_and_preserves_pending_peers() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 2);
    select(
        &mut state,
        r#"layout("placed", {kind:"floating", arrange(ctx) {
        return Object.fromEntries(ctx.windows.map(w => [w.id, {x:17,y:29,w:321,h:234}]));
    }});"#,
        "placed",
    );
    let peer_serial = state.core.layout.windows[&ids[1]]
        .pending
        .as_ref()
        .unwrap()
        .serial;
    let window = state.core.layout.windows[&ids[0]].window.clone();
    assert!(LayoutManager::begin_floating_move(&mut state, &window));
    let chosen = area(111, 123, 321, 234);
    LayoutManager::move_floating(&mut state, &window, chosen);
    LayoutManager::relayout(&mut state);
    assert_eq!(target(&state, ids[0]), chosen);
    assert_eq!(
        state.core.layout.windows[&ids[1]]
            .pending
            .as_ref()
            .unwrap()
            .serial,
        peer_serial
    );
    assert!(
        !state
            .core
            .layout
            .pending
            .as_ref()
            .unwrap()
            .targets
            .contains_key(&ids[0])
    );
    assert!(state.core.layout.windows[&ids[0]].pending.is_none());
    LayoutManager::finish_floating_move(&mut state, &window);
    assert_eq!(target(&state, ids[0]), chosen);
    assert!(state.core.layout.windows[&ids[0]].layout_managed);
    LayoutManager::relayout(&mut state);
    assert_eq!(target(&state, ids[0]), area(17, 29, 321, 234));
}

#[test]
fn floating_context_uses_saved_geometry_after_a_tiling_round_trip() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 1);
    let output = select(
        &mut state,
        r#"layout("free", {kind:"floating", arrange(ctx) {
        return Object.fromEntries(ctx.windows.map(w => [w.id, w.geometry]));
    }});"#,
        "free",
    );
    let chosen = area(101, 123, 432, 321);
    let window = state.core.layout.windows[&ids[0]].window.clone();
    LayoutManager::move_floating(&mut state, &window, chosen);
    LayoutManager::set_layout_on(&mut state, &output, None, "columns").unwrap();
    LayoutManager::set_layout_on(&mut state, &output, None, "free").unwrap();
    assert_eq!(target(&state, ids[0]), chosen);
    assert!(state.core.layout.warned.is_empty());
}

#[test]
fn new_free_windows_keep_client_size_and_use_insert_and_action_hooks() {
    let (_event_loop, mut display, mut state) = headless();
    let output = state.core.space.outputs().next().unwrap().clone();
    select(
        &mut state,
        r#"layout("free", {kind:"floating",
        insert: (ctx, window) => 1,
        arrange(ctx) { ctx.state.calls = (ctx.state.calls ?? 0) + 1; return {}; },
        actions: { reverse: ctx => ({order: ctx.windows.map(w => w.id).reverse()}) }
    });"#,
        "free",
    );
    let (_peers, ids) = map_windows(&mut display, &mut state, 3);
    assert_eq!(
        state.core.layout.outputs[&output].ws().tiled,
        ids.iter().rev().copied().collect::<Vec<_>>()
    );
    let window = state.core.layout.windows[&ids[0]].window.clone();
    assert_eq!(LayoutManager::initial_size(&mut state, &window), None);
    LayoutManager::run_layout_action(&mut state, "reverse", &[]);
    assert_eq!(state.core.layout.outputs[&output].ws().tiled, ids);
    assert!(
        state
            .core
            .layout
            .windows
            .values()
            .all(|window| return window.layout_managed && !window.is_tiled())
    );
    LayoutManager::focus_window_id(&mut state, ids[1]);
    LayoutManager::toggle_floating(&mut state);
    assert!(!state.core.layout.windows[&ids[1]].layout_managed);
    LayoutManager::toggle_floating(&mut state);
    assert!(state.core.layout.windows[&ids[1]].layout_managed);
    assert!(!state.core.layout.windows[&ids[1]].is_tiled());
    LayoutManager::run_layout_action(&mut state, "reverse", &[]);
    assert!(state.core.layout.outputs[&output].ws().floating.is_empty());
}

#[test]
fn free_stacking_follows_focus_without_changing_logical_order() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 4);
    let output = select(&mut state, FREE, "free");
    LayoutManager::focus_window_id(&mut state, ids[3]);
    LayoutManager::toggle_floating(&mut state);
    LayoutManager::focus_window_id(&mut state, ids[0]);
    assert_eq!(stack(&state), vec![ids[1], ids[2], ids[0], ids[3]]);
    assert_eq!(state.core.layout.outputs[&output].ws().tiled, ids[..3]);
    assert_eq!(sync_space(&mut state), 0);
    LayoutManager::set_layout_on(&mut state, &output, None, "columns").unwrap();
    assert_eq!(stack(&state), ids);
    assert_eq!(sync_space(&mut state), 0);
}

#[test]
fn moving_between_workspace_kinds_keeps_membership_and_saved_geometry() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 1);
    let output = select(&mut state, FREE, "free");
    let window = state.core.layout.windows[&ids[0]].window.clone();
    let chosen = area(91, 103, 321, 234);
    LayoutManager::move_floating(&mut state, &window, chosen);
    LayoutManager::focus_window_id(&mut state, ids[0]);
    LayoutManager::move_window_to_workspace(&mut state, 2);
    assert!(state.core.layout.windows[&ids[0]].is_tiled());
    assert!(
        state.core.layout.outputs[&output].workspaces[1]
            .tiled
            .contains(&ids[0])
    );
    LayoutManager::move_window_to_workspace(&mut state, 1);
    assert!(!state.core.layout.windows[&ids[0]].is_tiled());
    assert_eq!(target(&state, ids[0]), chosen);
}

#[test]
fn reload_changes_same_named_category_and_removed_layout_returns_to_columns() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 1);
    select(&mut state, FREE, "free");
    let window = state.core.layout.windows[&ids[0]].window.clone();
    let chosen = area(71, 89, 333, 222);
    LayoutManager::move_floating(&mut state, &window, chosen);
    let config = state.core.config.clone();
    for (source, tiled) in [(r#"layout("free", ctx => ({}));"#, true), (FREE, false)] {
        state
            .core
            .layout
            .set_config(&config, Some(load_programs(source)));
        LayoutManager::relayout(&mut state);
        assert_eq!(state.core.layout.windows[&ids[0]].is_tiled(), tiled);
        assert_eq!(state.core.layout.windows[&ids[0]].floating_rect, chosen);
    }
    state.core.layout.set_config(&config, None);
    LayoutManager::relayout(&mut state);
    assert!(state.core.layout.windows[&ids[0]].is_tiled());
}

#[test]
fn fullscreen_and_minimize_do_not_overwrite_free_restore_geometry() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 1);
    let output = select(&mut state, FREE, "free");
    let id = ids[0];
    let window = state.core.layout.windows[&id].window.clone();
    let chosen = area(51, 67, 333, 222);
    LayoutManager::move_floating(&mut state, &window, chosen);
    LayoutManager::focus_window_id(&mut state, id);
    LayoutManager::toggle_fullscreen(&mut state);
    assert_eq!(
        target(&state, id),
        LayoutManager::output_rect(&state, &output).unwrap()
    );
    assert_eq!(state.core.layout.windows[&id].floating_rect, chosen);
    LayoutManager::toggle_fullscreen(&mut state);
    assert_eq!(target(&state, id), chosen);
    LayoutManager::toggle_windowed_fullscreen(&mut state);
    assert_eq!(target(&state, id), chosen);
    LayoutManager::toggle_windowed_fullscreen(&mut state);
    LayoutManager::minimize_window(&mut state, id);
    LayoutManager::restore_window(&mut state, id);
    assert_eq!(target(&state, id), chosen);
}

#[test]
fn resize_survives_script_reflow_and_retiles_after_a_category_switch() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peer, window) = mapped_window(&mut display, &mut state);
    let id = state.core.layout.by_window(&window).unwrap().id;
    let output = select(&mut state, FREE, "free");
    let original = area(101, 111, 333, 222);
    LayoutManager::move_floating(&mut state, &window, original);
    assert!(LayoutManager::begin_resize(
        &mut state,
        &window,
        original,
        ResizeAnchor {
            fixed_right: false,
            fixed_bottom: false
        }
    ));
    let chosen = area(101, 111, 444, 333);
    LayoutManager::resize_floating(&mut state, &window, chosen);
    LayoutManager::relayout(&mut state);
    assert_eq!(target(&state, id), chosen);
    LayoutManager::set_layout_on(&mut state, &output, None, "columns").unwrap();
    assert_eq!(target(&state, id), chosen);
    LayoutManager::cancel_resize(&mut state, &window, original);
    assert!(state.core.layout.windows[&id].is_tiled());
    assert_eq!(
        target(&state, id),
        LayoutManager::layout_area(&state, &output).unwrap()
    );
    assert_eq!(state.core.layout.windows[&id].floating_rect, original);
}

#[test]
fn throttled_resize_repaints_only_the_window_output() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 1);
    let first = select(&mut state, FREE, "free");
    let second = second_output(&mut state);
    let window = state.core.layout.windows[&ids[0]].window.clone();
    let original = area(101, 111, 333, 222);
    LayoutManager::move_floating(&mut state, &window, original);
    assert!(LayoutManager::begin_resize(
        &mut state,
        &window,
        original,
        ResizeAnchor {
            fixed_right: false,
            fixed_bottom: false
        }
    ));

    fn idle(state: &mut State, output: &smithay::output::Output) {
        state.core.output_state(output).redraw_state = Default::default();
    }

    fn queued(state: &mut State, output: &smithay::output::Output) -> bool {
        return state.core.output_state(output).redraw_state.is_queued();
    }

    // The first configure forces a redraw; drop it so the next frame is the
    // one under test.
    idle(&mut state, &first);
    idle(&mut state, &second);

    // The client has not committed the new size yet, so the throttle sends no
    // configure, but the anchored rectangle moves: the window's output still
    // has to repaint.
    LayoutManager::resize_floating(&mut state, &window, area(101, 111, 444, 333));
    assert!(queued(&mut state, &first));
    assert!(!queued(&mut state, &second));

    // The commit that acknowledges the size also only touches the window's
    // output.
    idle(&mut state, &first);
    LayoutManager::on_window_commit(&mut state, &window);
    assert!(queued(&mut state, &first));
    assert!(!queued(&mut state, &second));
}

#[test]
fn cross_output_free_drag_adopts_target_policy_only_when_released() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 1);
    let first = select(&mut state, FREE, "free");
    let second = second_output(&mut state);
    let window = state.core.layout.windows[&ids[0]].window.clone();
    assert!(LayoutManager::begin_floating_move(&mut state, &window));
    assert!(LayoutManager::assign_output(
        &mut state,
        &window,
        second.clone()
    ));
    let dragged = area(2050, 100, 333, 222);
    LayoutManager::move_floating(&mut state, &window, dragged);
    LayoutManager::relayout_dirty(&mut state);
    assert_eq!(target(&state, ids[0]), dragged);
    assert!(state.core.layout.windows[&ids[0]].layout_managed);
    LayoutManager::finish_floating_move(&mut state, &window);
    assert_eq!(
        target(&state, ids[0]),
        LayoutManager::layout_area(&state, &second).unwrap()
    );
    assert!(state.core.layout.windows[&ids[0]].is_tiled());
    assert!(LayoutManager::assign_output(
        &mut state,
        &window,
        first.clone()
    ));
    LayoutManager::relayout_dirty(&mut state);
    assert_eq!(target(&state, ids[0]), area(130, 100, 333, 222));
    assert!(!state.core.layout.windows[&ids[0]].is_tiled());
}

#[test]
fn reorder_drag_can_enter_free_layout_and_cancel_back_to_tiling() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 1);
    state.core.layout.programs = Some(load_programs(FREE));
    let first = state.core.space.outputs().next().unwrap().clone();
    let second = second_output(&mut state);
    LayoutManager::set_layout_on(&mut state, &second, None, "free").unwrap();
    let window = state.core.layout.windows[&ids[0]].window.clone();
    let slot = LayoutManager::tiled_slot(&state, &window).unwrap();
    let remembered = state.core.layout.windows[&ids[0]].floating_rect;
    assert!(LayoutManager::begin_tiled_reorder(&mut state, &window));
    let dragged = area(2100, 100, 333, 222);
    LayoutManager::update_tiled_reorder(&mut state, &window, (2150.0, 150.0).into(), dragged);
    assert!(!state.core.layout.windows[&ids[0]].is_tiled());
    assert!(state.core.layout.windows[&ids[0]].drop_preview.is_none());
    LayoutManager::finish_tiled_reorder(&mut state, &window);
    assert_eq!(target(&state, ids[0]), dragged);
    LayoutManager::restore_tiled_slot(&mut state, &window, &slot);
    assert_eq!(state.core.layout.windows[&ids[0]].floating_rect, remembered);
    assert_eq!(state.core.layout.workspace_of(ids[0]), Some((first, 0)));
    assert!(state.core.layout.windows[&ids[0]].is_tiled());
}

#[test]
fn removed_output_migrates_free_geometry_and_keeps_logical_membership() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 1);
    let first = select(&mut state, FREE, "free");
    let second = second_output(&mut state);
    LayoutManager::set_layout_on(&mut state, &second, None, "free").unwrap();
    let window = state.core.layout.windows[&ids[0]].window.clone();
    LayoutManager::assign_output(&mut state, &window, second.clone());
    LayoutManager::move_floating(&mut state, &window, area(2050, 100, 333, 222));
    state.core.space.unmap_output(&second);
    LayoutManager::relayout_dirty(&mut state);
    assert_eq!(state.core.layout.workspace_of(ids[0]), Some((first, 0)));
    assert_eq!(target(&state, ids[0]), area(130, 100, 333, 222));
    assert!(!state.core.layout.windows[&ids[0]].is_tiled());
    assert!(state.core.layout.windows[&ids[0]].layout_managed);
    assert!(state.core.layout.outputs[&second].ws().tiled.is_empty());
}

#[test]
fn removed_large_output_keeps_free_restore_geometry_on_the_smaller_receiver() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 1);
    let first = select(&mut state, FREE, "free");
    let second = second_output(&mut state);
    LayoutManager::set_layout_on(&mut state, &second, None, "free").unwrap();
    first.change_current_state(
        Some(smithay::output::Mode {
            size: (4000, 2400).into(),
            refresh: 60_000,
        }),
        None,
        None,
        None,
    );
    let window = state.core.layout.windows[&ids[0]].window.clone();
    LayoutManager::move_floating(&mut state, &window, area(3600, 2000, 300, 200));
    LayoutManager::focus_window_id(&mut state, ids[0]);
    LayoutManager::toggle_fullscreen(&mut state);
    state.core.space.unmap_output(&first);
    LayoutManager::relayout_dirty(&mut state);
    let area = LayoutManager::layout_area(&state, &second).unwrap();
    let saved = state.core.layout.windows[&ids[0]].floating_rect;
    assert!(area.contains_rect(saved));
    LayoutManager::toggle_fullscreen(&mut state);
    assert_eq!(target(&state, ids[0]), saved);
}

#[test]
fn resize_completion_and_timeout_retile_after_a_category_switch() {
    for timeout in [false, true] {
        let (_event_loop, mut display, mut state) = headless();
        let (_peers, ids) = map_windows(&mut display, &mut state, 1);
        let output = select(&mut state, FREE, "free");
        let window = state.core.layout.windows[&ids[0]].window.clone();
        let size = if timeout {
            (333, 222).into()
        } else {
            committed_size(&window)
        };
        let original = Rectangle::new((101, 111).into(), size);
        LayoutManager::move_floating(&mut state, &window, original);
        assert!(LayoutManager::begin_resize(
            &mut state,
            &window,
            original,
            ResizeAnchor {
                fixed_right: false,
                fixed_bottom: false
            }
        ));
        LayoutManager::set_layout_on(&mut state, &output, None, "columns").unwrap();
        LayoutManager::end_resize(&mut state, &window);
        if timeout {
            state
                .core
                .layout
                .windows
                .get_mut(&ids[0])
                .unwrap()
                .resize
                .as_mut()
                .unwrap()
                .end_since = Some(Instant::now() - RESIZE_END_TIMEOUT);
            LayoutManager::tick(&mut state);
        }
        assert!(state.core.layout.windows[&ids[0]].resize.is_none());
        assert_eq!(
            target(&state, ids[0]),
            LayoutManager::layout_area(&state, &output).unwrap()
        );
        assert_eq!(state.core.layout.windows[&ids[0]].floating_rect, original);
    }
}

#[test]
fn fullscreen_interrupts_grabs_without_stale_events_overwriting_restore_geometry() {
    for mode in ["move", "resize", "reorder"] {
        let (_event_loop, mut display, mut state) = headless();
        let (_peers, ids) = map_windows(&mut display, &mut state, 1);
        let output = select(&mut state, FREE, "free");
        let window = state.core.layout.windows[&ids[0]].window.clone();
        let saved = area(61, 79, 333, 222);
        LayoutManager::move_floating(&mut state, &window, saved);
        LayoutManager::focus_window_id(&mut state, ids[0]);
        let slot = if mode == "reorder" {
            LayoutManager::set_layout_on(&mut state, &output, None, "columns").unwrap();
            let slot = LayoutManager::tiled_slot(&state, &window).unwrap();
            assert!(LayoutManager::begin_tiled_reorder(&mut state, &window));
            Some(slot)
        } else {
            if mode == "move" {
                assert!(LayoutManager::begin_floating_move(&mut state, &window));
            } else {
                assert!(LayoutManager::begin_resize(
                    &mut state,
                    &window,
                    saved,
                    ResizeAnchor {
                        fixed_right: false,
                        fixed_bottom: false
                    }
                ));
            }
            None
        };
        LayoutManager::toggle_fullscreen(&mut state);
        let fullscreen = target(&state, ids[0]);
        let stale = area(100, 100, 444, 333);
        LayoutManager::move_floating(&mut state, &window, stale);
        LayoutManager::resize_floating(&mut state, &window, stale);
        LayoutManager::cancel_resize(&mut state, &window, stale);
        LayoutManager::update_tiled_reorder(&mut state, &window, (150.0, 150.0).into(), stale);
        LayoutManager::finish_tiled_reorder(&mut state, &window);
        if let Some(slot) = slot {
            LayoutManager::cancel_tiled_reorder(&mut state, &window, &slot);
        }
        LayoutManager::finish_floating_move(&mut state, &window);
        assert_eq!(target(&state, ids[0]), fullscreen);
        let managed = &state.core.layout.windows[&ids[0]];
        assert_eq!(managed.fullscreen, Some(FullscreenMode::Fullscreen));
        assert_eq!(managed.floating_rect, saved);
        assert!(!managed.moving && managed.resize.is_none() && managed.drag_rect.is_none());
        LayoutManager::toggle_fullscreen(&mut state);
        LayoutManager::set_layout_on(&mut state, &output, None, "free").unwrap();
        assert_eq!(target(&state, ids[0]), saved);
    }
}

#[test]
fn minimizing_interrupts_grabs_without_stale_events_overwriting_free_geometry() {
    for mode in ["move", "resize", "reorder"] {
        let (_event_loop, mut display, mut state) = headless();
        let (_peers, ids) = map_windows(&mut display, &mut state, 1);
        let output = select(&mut state, FREE, "free");
        let window = state.core.layout.windows[&ids[0]].window.clone();
        let saved = area(61, 79, 333, 222);
        LayoutManager::move_floating(&mut state, &window, saved);
        if mode == "reorder" {
            LayoutManager::set_layout_on(&mut state, &output, None, "columns").unwrap();
            assert!(LayoutManager::begin_tiled_reorder(&mut state, &window));
        } else if mode == "move" {
            assert!(LayoutManager::begin_floating_move(&mut state, &window));
        } else {
            assert!(LayoutManager::begin_resize(
                &mut state,
                &window,
                saved,
                ResizeAnchor {
                    fixed_right: false,
                    fixed_bottom: false
                }
            ));
        }
        LayoutManager::minimize_window(&mut state, ids[0]);
        let hidden = target(&state, ids[0]);
        let stale = area(100, 100, 444, 333);
        LayoutManager::move_floating(&mut state, &window, stale);
        LayoutManager::resize_floating(&mut state, &window, stale);
        LayoutManager::cancel_resize(&mut state, &window, stale);
        LayoutManager::update_tiled_reorder(&mut state, &window, (150.0, 150.0).into(), stale);
        LayoutManager::finish_tiled_reorder(&mut state, &window);
        LayoutManager::finish_floating_move(&mut state, &window);
        assert_eq!(target(&state, ids[0]), hidden);
        let managed = &state.core.layout.windows[&ids[0]];
        assert_eq!(managed.floating_rect, saved);
        assert!(!managed.moving && managed.resize.is_none() && managed.drag_rect.is_none());
        assert!(!LayoutManager::begin_floating_move(&mut state, &window));
        assert!(!LayoutManager::begin_resize(
            &mut state,
            &window,
            stale,
            ResizeAnchor {
                fixed_right: false,
                fixed_bottom: false
            }
        ));
        LayoutManager::restore_window(&mut state, ids[0]);
        LayoutManager::set_layout_on(&mut state, &output, None, "free").unwrap();
        LayoutManager::resize_floating(&mut state, &window, stale);
        assert_eq!(target(&state, ids[0]), saved);
    }
}

#[test]
fn a_maximize_handling_layout_keeps_the_window_in_its_column() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 2);
    // A layout that positions maximized windows itself: room for two columns
    // side by side, and the focused one widens to the viewport when maximized.
    let source = r#"layout("scrolling", {
        handles_maximize: true,
        arrange(ctx) {
            const area = ctx.output.work_area;
            const result = {};
            ctx.windows.forEach((window, index) => {
                const w = window.maximized ? area.w : Math.floor(area.w / 2);
                result[window.id] = { x: area.x + index * (Math.floor(area.w / 2) + ctx.gap), y: area.y, w, h: area.h };
            });
            return result;
        },
    });"#;
    let output = select(&mut state, source, "scrolling");
    LayoutManager::focus_window_id(&mut state, ids[0]);
    assert!(LayoutManager::set_maximized(&mut state, ids[0], true));
    let managed = &state.core.layout.windows[&ids[0]];
    // `ctx.output.work_area` is the work area already inset by `ctx.gap`, which
    // is what the layout widened the column to.
    let area = LayoutManager::layout_area(&state, &output).unwrap();
    // The layout placed it at the full work-area width, at the first column's
    // origin: it stayed in the layout rather than being raised out of it.
    assert_eq!(managed.target_rect, area);
    assert!(managed.is_tiled());
}

#[test]
fn maximize_survives_a_switch_between_layout_kinds() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 1);
    let source = r#"layout("scrolling", {
        handles_maximize: true,
        arrange(ctx) {
            const area = ctx.output.work_area;
            const result = {};
            for (const window of ctx.windows) {
                result[window.id] = { x: area.x, y: area.y, w: window.maximized ? area.w : area.w / 2, h: area.h };
            }
            return result;
        },
    });"#;
    let output = select(&mut state, source, "scrolling");
    LayoutManager::focus_window_id(&mut state, ids[0]);
    assert!(LayoutManager::set_maximized(&mut state, ids[0], true));
    let area = LayoutManager::layout_area(&state, &output).unwrap();
    assert_eq!(state.core.layout.windows[&ids[0]].target_rect, area);

    // Switching to a layout that does not handle maximize hands the window
    // back to the compositor's work-area stretch; it must not stay at the
    // scrolling layout's rectangle or lose its maximized state.
    LayoutManager::set_layout_on(&mut state, &output, None, "columns").unwrap();
    assert!(state.core.layout.windows[&ids[0]].maximized);
    // Read the value the new arrangement produced: a switch goes through the
    // pending transaction, so `target()` sees it before it is applied.
    assert_eq!(
        target(&state, ids[0]),
        LayoutManager::work_area(&state, &output).unwrap()
    );
}

#[test]
fn a_maximize_handling_layout_falls_back_when_arrange_throws() {
    let (_event_loop, mut display, mut state) = headless();
    state.core.layout.animations.enable = false;
    let (_peers, ids) = map_windows(&mut display, &mut state, 1);
    let good = r#"layout("scrolling", {
        handles_maximize: true,
        arrange(ctx) {
            const area = ctx.output.work_area;
            const result = {};
            for (const window of ctx.windows) {
                result[window.id] = { x: area.x, y: area.y, w: window.maximized ? area.w : area.w / 2, h: area.h };
            }
            return result;
        },
    });"#;
    let output = select(&mut state, good, "scrolling");
    LayoutManager::focus_window_id(&mut state, ids[0]);
    assert!(LayoutManager::set_maximized(&mut state, ids[0], true));
    let maximized = target(&state, ids[0]);

    // The layout starts throwing while the window is maximized. A broken
    // script must not strand the window at the old scrolling rectangle: the
    // fallback takes over, and the maximized window gets the work area.
    state.core.layout.programs = Some(load_programs(
        r#"layout("scrolling", {
            handles_maximize: true,
            arrange(ctx) { throw Error("boom"); },
        });"#,
    ));
    LayoutManager::relayout(&mut state);
    assert_ne!(maximized, target(&state, ids[0]));
    assert_eq!(
        target(&state, ids[0]),
        LayoutManager::work_area(&state, &output).unwrap()
    );
}

#[test]
fn the_maximize_effect_toggles_the_focused_window_and_agrees_with_the_action() {
    let (_event_loop, mut display, mut state) = headless();
    state.core.layout.animations.enable = false;
    let (_peers, ids) = map_windows(&mut display, &mut state, 2);
    let source = r#"layout("scrolling", {
        handles_maximize: true,
        arrange(ctx) {
            const area = ctx.output.work_area;
            const result = {};
            for (const window of ctx.windows) {
                result[window.id] = { x: area.x, y: area.y, w: window.maximized ? area.w : area.w / 2, h: area.h };
            }
            return result;
        },
        actions: {
            "maximize-column"(ctx) { return { maximize: "toggle" }; },
            "restore-column"(ctx) { return { maximize: false }; },
        },
    });"#;
    let output = select(&mut state, source, "scrolling");
    LayoutManager::focus_window_id(&mut state, ids[0]);
    let half = target(&state, ids[0]);
    let area = LayoutManager::layout_area(&state, &output).unwrap();

    // The layout action flips `window.maximized`, the same state the
    // `toggle-maximized` action reads, so the column widens.
    LayoutManager::run_layout_action(&mut state, "maximize-column", &[]);
    assert!(state.core.layout.windows[&ids[0]].maximized);
    assert_eq!(target(&state, ids[0]), area);

    // The compositor action restores it, and the layout lays the column back
    // out at its stored width.
    LayoutManager::set_maximized(&mut state, ids[0], false);
    assert!(!state.core.layout.windows[&ids[0]].maximized);
    assert_eq!(target(&state, ids[0]).size.w, half.size.w);

    // Restoring an already-restored window is a no-op, not an error.
    LayoutManager::run_layout_action(&mut state, "restore-column", &[]);
    assert!(!state.core.layout.windows[&ids[0]].maximized);

    // A second window keeps its own state: maximizing one does not touch the
    // other.
    LayoutManager::focus_window_id(&mut state, ids[1]);
    LayoutManager::run_layout_action(&mut state, "maximize-column", &[]);
    assert!(state.core.layout.windows[&ids[1]].maximized);
    assert!(!state.core.layout.windows[&ids[0]].maximized);
}

#[test]
fn the_maximize_effect_on_an_empty_workspace_does_nothing() {
    let (_event_loop, _display, mut state) = headless();
    state.core.layout.animations.enable = false;
    let source = r#"layout("scrolling", {
        handles_maximize: true,
        arrange(ctx) { return {}; },
        actions: { "maximize-column"(ctx) { return { maximize: "toggle" }; } },
    });"#;
    let output = state.core.space.outputs().next().unwrap().clone();
    state.core.layout.programs = Some(load_programs(source));
    LayoutManager::set_layout_on(&mut state, &output, None, "scrolling").unwrap();
    // No window is focused, so the effect has nothing to act on. It must not
    // panic or maximize some unrelated window.
    LayoutManager::run_layout_action(&mut state, "maximize-column", &[]);
    assert!(
        state
            .core
            .layout
            .windows
            .values()
            .all(|window| return !window.maximized)
    );
}

#[test]
fn inserting_next_to_a_maximized_column_keeps_the_order() {
    let (_event_loop, mut display, mut state) = headless();
    state.core.layout.animations.enable = false;
    let (_peers, ids) = map_windows(&mut display, &mut state, 1);
    let source = r#"layout("scrolling", {
        handles_maximize: true,
        arrange(ctx) {
            const area = ctx.output.work_area;
            const result = {};
            ctx.windows.forEach((window, index) => {
                const w = window.maximized ? area.w : Math.floor(area.w / 2);
                result[window.id] = { x: area.x + index * (w + ctx.gap), y: area.y, w, h: area.h };
            });
            return result;
        },
        insert(ctx, window) {
            const index = ctx.windows.findIndex((existing) => existing.id === ctx.focused);
            return index >= 0 ? index + 2 : ctx.windows.length + 1;
        },
    });"#;
    select(&mut state, source, "scrolling");
    LayoutManager::focus_window_id(&mut state, ids[0]);
    assert!(LayoutManager::set_maximized(&mut state, ids[0], true));

    // A new window opens to the right of the focused (maximized) column, and
    // the maximized column keeps its full width: inserting does not collapse
    // a maximized column back to its stored width.
    let (_peer, window) = mapped_window(&mut display, &mut state);
    let new_id = state.core.layout.by_window(&window).unwrap().id;
    let output = state.core.space.outputs().next().unwrap().clone();
    assert_eq!(
        state.core.layout.outputs[&output].ws().tiled,
        vec![ids[0], new_id]
    );
    assert!(state.core.layout.windows[&ids[0]].maximized);
    assert_eq!(
        target(&state, ids[0]).size.w,
        LayoutManager::layout_area(&state, &output).unwrap().size.w
    );
}

#[test]
fn a_layout_can_hide_a_window_without_minimizing_it() {
    let (_event_loop, mut display, mut state) = headless();
    state.core.layout.animations.enable = false;
    let (_peers, ids) = map_windows(&mut display, &mut state, 2);
    let source = r#"layout("stack", {
        handles_maximize: true,
        arrange(ctx) {
            const area = ctx.output.work_area;
            const result = {};
            // Only the first window shows; the rest are stacked behind it.
            ctx.windows.forEach((window, index) => {
                result[window.id] = index === 0 ? { x: area.x, y: area.y, w: area.w, h: area.h } : null;
            });
            return result;
        },
    });"#;
    select(&mut state, source, "stack");
    LayoutManager::relayout(&mut state);
    let output = state.core.space.outputs().next().unwrap().clone();
    let area = LayoutManager::layout_area(&state, &output).unwrap();

    assert_eq!(target(&state, ids[0]), area);
    // The hidden window reserves no geometry and is not drawn.
    assert!(state.core.layout.windows[&ids[1]].layout_hidden);
    let view = state.core.layout.view(&output, area, Instant::now());
    let drawn = state
        .core
        .layout
        .windows_on_output(&output, &view, Instant::now(), &state.core.space)
        .iter()
        .map(|placed| return placed.managed.id)
        .collect::<Vec<_>>();
    assert_eq!(drawn, vec![ids[0]]);
    // It is still minimized == false, so the taskbar and IPC keep it.
    assert!(!state.core.layout.windows[&ids[1]].minimized);

    // Switching to a layout that does not hide brings it back.
    LayoutManager::set_layout_on(&mut state, &output, None, "columns").unwrap();
    assert!(!state.core.layout.windows[&ids[1]].layout_hidden);
}
