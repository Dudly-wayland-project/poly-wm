//! Exercise the documented scrolling script through real compositor operations.

use super::regression::map_windows;
use super::*;
use crate::core::test_support::{headless, load_programs, mapped_window};

const SCRIPT: &str = include_str!("../../../../docs/examples/scrolling.js");

fn select(state: &mut State) -> smithay::output::Output {
    state.core.layout.programs = Some(load_programs(SCRIPT));
    state.core.layout.animations.enable = false;
    let output = state.core.space.outputs().next().unwrap().clone();
    LayoutManager::set_layout_on(state, &output, None, "scrolling").unwrap();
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

fn action(state: &mut State, name: &str) {
    LayoutManager::run_layout_action(state, name, &[]);
}

#[test]
fn consume_split_reorder_and_expel_preserve_column_width() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 3);
    let output = select(&mut state);
    LayoutManager::focus_window_id(&mut state, ids[0]);
    LayoutManager::run_layout_action(&mut state, "resize-column", &["80".into()]);
    let width = target(&state, ids[0]).size.w;
    action(&mut state, "consume-window-into-column");
    let first = target(&state, ids[0]);
    let second = target(&state, ids[1]);
    let area = LayoutManager::layout_area(&state, &output).unwrap();
    assert_eq!(first.loc.x, second.loc.x);
    assert_eq!(first.size.w, width);
    assert_eq!(second.size.w, width);
    assert!(first.loc.y + first.size.h < second.loc.y);
    assert_eq!(second.loc.y + second.size.h, area.loc.y + area.size.h);

    action(&mut state, "move-window-down");
    assert_eq!(
        state.core.layout.outputs[&output].ws().tiled,
        vec![ids[1], ids[0], ids[2]]
    );
    assert_eq!(target(&state, ids[1]).size.w, width);
    action(&mut state, "move-column-right");
    assert_eq!(
        state.core.layout.outputs[&output].ws().tiled,
        vec![ids[2], ids[1], ids[0]]
    );
    action(&mut state, "expel-window-from-column");
    assert_eq!(target(&state, ids[0]).size.w, width);
    assert_eq!(target(&state, ids[1]).size.w, width);
    assert_eq!(target(&state, ids[0]).size.h, area.size.h);
    assert_ne!(target(&state, ids[0]).loc.x, target(&state, ids[1]).loc.x);
}

#[test]
fn tabbed_focus_hides_unmaps_and_reveals_without_minimizing() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 3);
    let output = select(&mut state);
    LayoutManager::focus_window_id(&mut state, ids[0]);
    action(&mut state, "consume-window-into-column");
    action(&mut state, "toggle-column-tabbed-display");
    assert!(state.core.layout.windows[&ids[1]].layout_hidden);
    assert!(!state.core.layout.windows[&ids[1]].minimized);
    assert!(
        state
            .core
            .space
            .element_location(&state.core.layout.windows[&ids[1]].window)
            .is_none()
    );
    action(&mut state, "focus-down");
    assert_eq!(focused_id(&state), Some(ids[1]));
    assert!(state.core.layout.windows[&ids[0]].layout_hidden);
    assert!(!state.core.layout.windows[&ids[1]].layout_hidden);
    action(&mut state, "focus-right");
    action(&mut state, "focus-left");
    assert_eq!(focused_id(&state), Some(ids[1]));
    LayoutManager::focus_window_id(&mut state, ids[0]);
    assert!(!state.core.layout.windows[&ids[0]].layout_hidden);
    assert!(state.core.layout.windows[&ids[1]].layout_hidden);
    LayoutManager::set_layout_on(&mut state, &output, None, "columns").unwrap();
    assert!(
        ids.iter()
            .all(|id| return !state.core.layout.windows[id].layout_hidden)
    );
}

#[test]
fn grouping_and_width_survive_minimize_fullscreen_and_removing_the_first_member() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 3);
    select(&mut state);
    LayoutManager::focus_window_id(&mut state, ids[0]);
    action(&mut state, "consume-window-into-column");
    LayoutManager::run_layout_action(&mut state, "resize-column", &["77".into()]);
    let width = target(&state, ids[0]).size.w;
    LayoutManager::minimize_window(&mut state, ids[1]);
    LayoutManager::restore_window(&mut state, ids[1]);
    assert_eq!(target(&state, ids[0]).loc.x, target(&state, ids[1]).loc.x);
    LayoutManager::toggle_fullscreen(&mut state);
    LayoutManager::focus_window_id(&mut state, ids[0]);
    action(&mut state, "move-column-right");
    // Fullscreen ids are excluded from action order validation, not mistaken
    // for a malformed permutation.
    assert!(
        state
            .core
            .layout
            .outputs
            .values()
            .any(|output| return output.ws().tiled[0] == ids[2])
    );
    LayoutManager::focus_window_id(&mut state, ids[1]);
    LayoutManager::toggle_fullscreen(&mut state);
    assert_eq!(target(&state, ids[0]).loc.x, target(&state, ids[1]).loc.x);
    let root = state.core.layout.windows[&ids[0]].root.clone();
    LayoutManager::remove_window(&mut state, &root);
    LayoutManager::relayout_dirty(&mut state);
    assert_eq!(target(&state, ids[1]).size.w, width);
}

#[test]
fn inserted_windows_follow_the_whole_column_and_keep_the_existing_group() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 3);
    let output = select(&mut state);
    LayoutManager::focus_window_id(&mut state, ids[0]);
    action(&mut state, "consume-window-into-column");
    let (_peer, window) = mapped_window(&mut display, &mut state);
    let id = state.core.layout.by_window(&window).unwrap().id;
    LayoutManager::relayout(&mut state);
    assert_eq!(
        state.core.layout.outputs[&output].ws().tiled,
        vec![ids[0], ids[1], id, ids[2]]
    );
    assert_eq!(target(&state, ids[0]).loc.x, target(&state, ids[1]).loc.x);
    assert_ne!(target(&state, id).loc.x, target(&state, ids[1]).loc.x);
}

#[test]
fn failed_script_unhides_windows_and_detached_windows_cannot_be_hidden() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 2);
    select(&mut state);
    LayoutManager::focus_window_id(&mut state, ids[0]);
    action(&mut state, "consume-window-into-column");
    action(&mut state, "toggle-column-tabbed-display");
    assert!(state.core.layout.windows[&ids[1]].layout_hidden);
    state.core.layout.programs = Some(load_programs(
        r#"layout("scrolling", ctx => { throw Error('test'); });"#,
    ));
    LayoutManager::relayout(&mut state);
    assert!(
        ids.iter()
            .all(|id| return !state.core.layout.windows[id].layout_hidden)
    );
    LayoutManager::focus_window_id(&mut state, ids[1]);
    LayoutManager::toggle_floating(&mut state);
    state.core.layout.programs = Some(load_programs(&format!(
        "layout('scrolling', ctx => ({{ {}: {{ hidden: true }} }}));",
        ids[1]
    )));
    LayoutManager::relayout(&mut state);
    assert!(!state.core.layout.windows[&ids[1]].layout_hidden);
    assert!(
        state
            .core
            .space
            .element_location(&state.core.layout.windows[&ids[1]].window)
            .is_some()
    );
}

#[test]
fn a_script_hidden_focused_window_cannot_keep_keyboard_focus() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 2);
    let output = select(&mut state);
    LayoutManager::focus_window_id(&mut state, ids[0]);
    state.core.layout.programs = Some(load_programs(
        "layout('scrolling', ctx => Object.fromEntries(ctx.windows.map(w => [w.id, null])));",
    ));
    LayoutManager::relayout(&mut state);
    crate::core::focus::update_keyboard_focus(&mut state);
    assert!(crate::core::focus::focused_window_root(&state).is_none());
    assert!(
        state
            .core
            .seat
            .get_keyboard()
            .unwrap()
            .current_focus()
            .is_none()
    );
    assert!(visible_focus(&state, state.core.layout.outputs[&output].ws()).is_none());
}
