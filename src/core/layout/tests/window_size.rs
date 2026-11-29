//! Initial rule sizes: configure prediction, floating seeds and size ownership.

use poly_config::WindowSize;

use super::incremental::second_output;
use super::regression::load_programs;
use super::*;
use crate::core::test_support::{headless, unmapped_window};

fn rule(width: Option<i32>, height: Option<i32>) -> WindowRule {
    return WindowRule {
        float: Some(true),
        size: Some(WindowSize { width, height }),
        ..Default::default()
    };
}

fn hints(window: &Window, min: (i32, i32), max: (i32, i32)) {
    with_states(window.toplevel().unwrap().wl_surface(), |states| {
        let mut cached = states.cached_state.get::<SurfaceCachedState>();
        let current = cached.current();
        current.min_size = min.into();
        current.max_size = max.into();
    });
}

fn map(state: &mut State, window: &Window) -> u64 {
    let root = window.toplevel().unwrap().wl_surface().clone();
    return LayoutManager::map_window(state, window, &root);
}

#[test]
fn floating_rule_is_sent_in_the_first_configure_and_centered_on_map() {
    let (_event_loop, mut display, mut state) = headless();
    state.core.config.window_rules = vec![rule(Some(640), Some(480))];
    let (_peer, window) = unmapped_window(&mut display, &mut state);
    let root = window.toplevel().unwrap().wl_surface().clone();
    crate::core::window::on_root_commit(&mut state, &root);
    assert_eq!(
        window
            .toplevel()
            .unwrap()
            .with_pending_state(|pending| return pending.size),
        Some((640, 480).into())
    );
    assert!(state.core.unmapped_windows[&root].initial_configure_sent);
    let id = map(&mut state, &window);
    let output = state.core.layout.windows[&id].output.clone().unwrap();
    let available = LayoutManager::layout_area(&state, &output).unwrap();
    let expected = area(
        available.loc.x + (available.size.w - 640) / 2,
        available.loc.y + (available.size.h - 480) / 2,
        640,
        480,
    );
    assert_eq!(state.core.layout.windows[&id].target_rect, expected);
    assert_eq!(state.core.layout.windows[&id].floating_rect, expected);
}

#[test]
fn partial_sizes_keep_the_other_axis_client_chosen_even_with_hints() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peer, window) = unmapped_window(&mut display, &mut state);
    hints(&window, (200, 150), (800, 600));
    for (size, expected) in [
        (rule(Some(1000), None), (800, 0)),
        (rule(None, Some(10)), (0, 150)),
    ] {
        state.core.config.window_rules = vec![size];
        assert_eq!(
            LayoutManager::initial_size(&mut state, &window),
            Some(expected.into())
        );
    }
    let output = state.core.space.outputs().next().unwrap().clone();
    let rect = rule_initial_rect(
        &state,
        &window,
        Some(&output),
        WindowSize {
            width: Some(700),
            height: None,
        },
        (320, 240).into(),
    );
    assert_eq!(rect.size, (700, 240).into());
}

#[test]
fn rule_size_uses_selected_output_area_gap_and_client_constraints() {
    let (_event_loop, mut display, mut state) = headless();
    let output = second_output(&mut state);
    state.core.config.general.gap = 16;
    state.core.config.window_rules = vec![WindowRule {
        open_on_output: Some("second".into()),
        ..rule(Some(i32::MAX), Some(i32::MAX))
    }];
    let (_peer, window) = unmapped_window(&mut display, &mut state);
    let available = LayoutManager::layout_area(&state, &output).unwrap();
    assert_eq!(
        LayoutManager::initial_size(&mut state, &window),
        Some(available.size)
    );
    hints(&window, (1500, 100), (0, 400));
    assert_eq!(
        LayoutManager::initial_size(&mut state, &window),
        Some((1500, 400).into())
    );
    let id = map(&mut state, &window);
    let managed = &state.core.layout.windows[&id];
    assert_eq!(managed.output, Some(output));
    assert_eq!(managed.target_rect.size, (1500, 400).into());
    assert_eq!(
        managed.target_rect.loc.x,
        available.loc.x + (available.size.w - 1500) / 2
    );
    assert_eq!(
        managed.target_rect.loc.y,
        available.loc.y + (available.size.h - 400) / 2
    );
}

#[test]
fn tiling_ignores_rule_size_and_first_matching_rule_still_wins() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peer, window) = unmapped_window(&mut display, &mut state);
    state.core.config.window_rules = vec![WindowRule {
        float: Some(false),
        ..rule(Some(321), Some(234))
    }];
    let output = state.core.space.outputs().next().unwrap().clone();
    let available = LayoutManager::layout_area(&state, &output).unwrap();
    assert_eq!(
        LayoutManager::initial_size(&mut state, &window),
        Some(available.size)
    );
    state.core.config.window_rules = vec![
        WindowRule {
            float: Some(true),
            ..Default::default()
        },
        rule(Some(321), Some(234)),
    ];
    assert_eq!(LayoutManager::initial_size(&mut state, &window), None);
    let id = map(&mut state, &window);
    assert_ne!(
        state.core.layout.windows[&id].target_rect.size,
        (321, 234).into()
    );
}

#[test]
fn automatically_floating_windows_honor_sizes_unless_explicitly_tiled() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peer, window) = unmapped_window(&mut display, &mut state);
    hints(&window, (400, 300), (400, 300));
    state.core.config.window_rules = vec![WindowRule {
        float: None,
        ..rule(Some(640), Some(480))
    }];
    assert_eq!(
        LayoutManager::initial_size(&mut state, &window),
        Some((400, 300).into())
    );
    let id = map(&mut state, &window);
    assert!(!state.core.layout.windows[&id].layout_managed);
    assert_eq!(
        state.core.layout.windows[&id].target_rect.size,
        (400, 300).into()
    );
}

#[test]
fn floating_layout_hooks_receive_rule_geometry_without_speculative_execution() {
    let (_event_loop, mut display, mut state) = headless();
    state.core.layout.programs = Some(load_programs(
        r#"layout("free", {kind: "floating",
        insert(ctx, window) {
            if (window.geometry.w !== 640 || window.geometry.h !== 480) throw Error("wrong insert size");
            ctx.state.inserted = true;
            return 1;
        },
        arrange(ctx) {
            if (!ctx.windows.length) return {};
            if (!ctx.state.inserted || ctx.state.arranged) throw Error("speculative execution");
            ctx.state.arranged = true;
            return Object.fromEntries(ctx.windows.map(w => [w.id, w.geometry]));
        }
    });"#,
    ));
    let output = state.core.space.outputs().next().unwrap().clone();
    LayoutManager::set_layout_on(&mut state, &output, None, "free").unwrap();
    state.core.config.window_rules = vec![WindowRule {
        float: Some(false),
        ..rule(Some(640), Some(480))
    }];
    let (_peer, window) = unmapped_window(&mut display, &mut state);
    assert_eq!(
        LayoutManager::initial_size(&mut state, &window),
        Some((640, 480).into())
    );
    let id = map(&mut state, &window);
    assert!(state.core.layout.windows[&id].layout_managed);
    assert!(!state.core.layout.windows[&id].is_tiled());
    assert_eq!(
        state.core.layout.windows[&id].target_rect.size,
        (640, 480).into()
    );
    assert!(
        state.core.layout.warned.is_empty(),
        "{:?}",
        state.core.layout.warned
    );
}

#[test]
fn floating_layout_can_override_rule_seed() {
    let (_event_loop, mut display, mut state) = headless();
    state.core.layout.programs = Some(load_programs(
        r#"layout("free", {kind: "floating", arrange: ctx =>
        Object.fromEntries(ctx.windows.map(w => [w.id, {x: 30, y: 40, w: 321, h: 234}]))});"#,
    ));
    let output = state.core.space.outputs().next().unwrap().clone();
    LayoutManager::set_layout_on(&mut state, &output, None, "free").unwrap();
    state.core.config.window_rules = vec![WindowRule {
        float: None,
        ..rule(Some(640), Some(480))
    }];
    let (_peer, window) = unmapped_window(&mut display, &mut state);
    assert_eq!(
        LayoutManager::initial_size(&mut state, &window),
        Some((640, 480).into())
    );
    let id = map(&mut state, &window);
    assert_eq!(
        state.core.layout.windows[&id].target_rect,
        area(30, 40, 321, 234)
    );
    assert!(state.core.layout.warned.is_empty());
}

#[test]
fn rule_size_does_not_reset_manual_geometry_but_reapplies_on_remap() {
    let (_event_loop, mut display, mut state) = headless();
    state.core.layout.animations.enable = false;
    state.core.config.window_rules = vec![rule(Some(640), Some(480))];
    let (_peer, window) = unmapped_window(&mut display, &mut state);
    let id = map(&mut state, &window);
    let chosen = area(40, 50, 333, 222);
    LayoutManager::move_floating(&mut state, &window, chosen);
    state.core.config.window_rules = vec![rule(Some(800), Some(600))];
    let config = state.core.config.clone();
    state.core.layout.set_config(&config, None);
    LayoutManager::relayout(&mut state);
    LayoutManager::on_window_commit(&mut state, &window);
    assert_eq!(state.core.layout.windows[&id].target_rect, chosen);
    let root = window.toplevel().unwrap().wl_surface().clone();
    LayoutManager::remove_window(&mut state, &root);
    assert_eq!(
        LayoutManager::initial_size(&mut state, &window),
        Some((800, 600).into())
    );
    let remapped = map(&mut state, &window);
    assert_ne!(id, remapped);
    assert_eq!(
        state.core.layout.windows[&remapped].target_rect.size,
        (800, 600).into()
    );
}
