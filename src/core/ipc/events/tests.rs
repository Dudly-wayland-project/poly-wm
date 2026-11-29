//! Snapshot invalidation and event replay against a real headless core.

use poly_ipc::{EventStreamState, LayoutKind, OutputAction};
use smithay::backend::input::InputTime;
use smithay::input::pointer::MotionEvent;
use smithay::utils::SERIAL_COUNTER;

use super::*;
use crate::core::test_support::{headless, load_programs, mapped_window};

#[test]
fn maximizing_and_restoring_replay_without_membership_changes() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peer, window) = mapped_window(&mut display, &mut state);
    let id = state.core.layout.by_window(&window).unwrap().id;
    resync(&mut state);
    let mut replica = state.core.ipc.events.clone();
    let workspace = replica.windows.window(id).unwrap().workspace;
    for maximized in [true, false] {
        assert!(LayoutManager::set_maximized(&mut state, id, maximized));
        let changes = replay(&mut state, &mut replica);
        assert!(changes.iter().any(|event| return matches!(event, Event::WindowOpenedOrChanged { window } if window.id == id && window.is_maximized == maximized)));
        assert_eq!(replica.windows.window(id).unwrap().workspace, workspace);
        assert!(!replica.windows.window(id).unwrap().is_floating);
    }
}

#[test]
fn floating_layout_reload_and_membership_replay_to_live_state() {
    let (_event_loop, mut display, mut state) = headless();
    let (_first_peer, first) = mapped_window(&mut display, &mut state);
    let (_second_peer, second) = mapped_window(&mut display, &mut state);
    let first_id = state.core.layout.by_window(&first).unwrap().id;
    let second_id = state.core.layout.by_window(&second).unwrap().id;
    let output = state.core.space.outputs().next().unwrap().clone();
    let free = r#"layout("custom", {kind:"floating", arrange: ctx => ({})});"#;
    let tiled = r#"layout("custom", ctx => ({}));"#;
    let config = state.core.config.clone();
    state
        .core
        .layout
        .set_config(&config, Some(load_programs(tiled)));
    LayoutManager::set_layout_on(&mut state, &output, None, "custom").unwrap();
    LayoutManager::minimize_window(&mut state, second_id);
    resync(&mut state);
    let mut replica = state.core.ipc.events.clone();
    for (source, kind) in [
        (free, LayoutKind::Floating),
        (tiled, LayoutKind::Tiling),
        (free, LayoutKind::Floating),
    ] {
        state
            .core
            .layout
            .set_config(&config, Some(load_programs(source)));
        LayoutManager::relayout(&mut state);
        let changes = replay(&mut state, &mut replica);
        assert!(changes.iter().any(|event| return matches!(event,
            Event::LayoutChanged { name, kind: actual, .. } if name == "custom" && *actual == kind)));
        assert!(
            !changes
                .iter()
                .any(|event| return matches!(event, Event::WorkspacesChanged { .. }))
        );
        assert_eq!(replica.workspace("headless", 1).unwrap().layout_kind, kind);
        for id in [first_id, second_id] {
            let window = replica.windows.window(id).unwrap();
            assert_eq!(window.is_floating, kind == LayoutKind::Floating);
            assert_eq!(window.is_layout_managed, Some(true));
        }
        assert!(replica.windows.window(second_id).unwrap().is_minimized);
    }
    LayoutManager::focus_window_id(&mut state, first_id);
    replay(&mut state, &mut replica);
    for managed in [false, true] {
        LayoutManager::toggle_floating(&mut state);
        let changes = replay(&mut state, &mut replica);
        assert!(changes.iter().any(|event| return matches!(event,
            Event::WindowOpenedOrChanged { window } if window.id == first_id && window.is_layout_managed == Some(managed))));
        assert!(
            !changes
                .iter()
                .any(|event| return matches!(event, Event::FloatingChanged { .. }))
        );
        assert!(replica.windows.window(first_id).unwrap().is_floating);
    }
    let mut fresh = EventStreamState::default();
    for event in replica.replicate() {
        assert!(fresh.apply(event).is_none());
    }
    assert_live(&state, &fresh);

    let window_storage = state.core.ipc.events.windows.windows.as_ptr();
    let workspace_storage = state.core.ipc.events.workspaces.workspaces.as_ptr();
    for offset in 0..100 {
        LayoutManager::move_floating(
            &mut state,
            &first,
            smithay::utils::Rectangle::new((offset, offset).into(), (300, 200).into()),
        );
        LayoutManager::tick(&mut state);
        assert!(replay(&mut state, &mut replica).is_empty());
        assert_eq!(
            state.core.ipc.events.windows.windows.as_ptr(),
            window_storage
        );
        assert_eq!(
            state.core.ipc.events.workspaces.workspaces.as_ptr(),
            workspace_storage
        );
    }
}

fn assert_live(state: &State, replica: &EventStreamState) {
    assert_eq!(replica.workspaces.workspaces, workspaces(state));
    assert_eq!(replica.windows.windows, windows(state));
    assert_eq!(
        replica.outputs.outputs,
        outputs(state)
            .into_iter()
            .map(|output| return (output.name.clone(), output))
            .collect()
    );
}

fn replay(state: &mut State, replica: &mut EventStreamState) -> Vec<Event> {
    let changes = diff(state);
    for event in &changes {
        assert!(replica.apply(event.clone()).is_none());
    }
    assert_live(state, replica);
    assert_live(state, &state.core.ipc.events);
    return changes;
}

#[test]
fn pointer_motion_and_ticks_keep_snapshot_allocations() {
    let (_event_loop, _display, mut state) = headless();
    resync(&mut state);
    let workspace_storage = state.core.ipc.events.workspaces.workspaces.as_ptr();
    let output_storage = state.core.ipc.events.outputs.outputs["headless"]
        .name
        .as_ptr();
    let pointer = state.core.seat.get_pointer().unwrap();
    for i in 0..1000 {
        pointer.motion(
            &mut state,
            None,
            &MotionEvent {
                location: (f64::from(i % 500), 100.0).into(),
                serial: SERIAL_COUNTER.next_serial(),
                time: InputTime::from_millis(i),
            },
        );
        LayoutManager::tick(&mut state);
        assert!(diff(&mut state).is_empty());
        assert_eq!(
            state.core.ipc.events.workspaces.workspaces.as_ptr(),
            workspace_storage
        );
        assert_eq!(
            state.core.ipc.events.outputs.outputs["headless"]
                .name
                .as_ptr(),
            output_storage
        );
    }
}

#[test]
fn pointer_crossing_empty_outputs_updates_workspace_focus() {
    use smithay::output::{Mode, PhysicalProperties, Subpixel};

    let (_event_loop, _display, mut state) = headless();
    let second = smithay::output::Output::new(
        "second".to_owned(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: String::new(),
            model: String::new(),
            serial_number: String::new(),
        },
    );
    second.change_current_state(
        Some(Mode {
            size: (800, 600).into(),
            refresh: 60_000,
        }),
        None,
        None,
        Some((1920, 0).into()),
    );
    state.core.space.map_output(&second, (1920, 0));
    resync(&mut state);
    let mut replica = state.core.ipc.events.clone();
    let output_storage = state.core.ipc.events.outputs.outputs["headless"]
        .name
        .as_ptr();
    let pointer = state.core.seat.get_pointer().unwrap();
    pointer.motion(
        &mut state,
        None,
        &MotionEvent {
            location: (2000.0, 100.0).into(),
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::from_millis(1),
        },
    );
    let changes = replay(&mut state, &mut replica);
    assert!(matches!(
        changes.as_slice(),
        [Event::WorkspacesChanged { .. }]
    ));
    assert_eq!(
        replica.active_workspace().unwrap().output.as_deref(),
        Some("second")
    );
    assert_eq!(
        state.core.ipc.events.outputs.outputs["headless"]
            .name
            .as_ptr(),
        output_storage
    );
}

#[test]
fn floating_cross_output_and_geometry_only_changes_replay_correctly() {
    use smithay::output::{Mode, PhysicalProperties, Subpixel};
    use smithay::utils::Rectangle;

    let (_event_loop, mut display, mut state) = headless();
    let (_peer, window) = mapped_window(&mut display, &mut state);
    let id = state.core.layout.by_window(&window).unwrap().id;
    let second = smithay::output::Output::new(
        "second".to_owned(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: String::new(),
            model: String::new(),
            serial_number: String::new(),
        },
    );
    second.change_current_state(
        Some(Mode {
            size: (800, 600).into(),
            refresh: 60_000,
        }),
        None,
        None,
        Some((1920, 0).into()),
    );
    state.core.space.map_output(&second, (1920, 0));
    resync(&mut state);
    let mut replica = state.core.ipc.events.clone();
    let rect = Rectangle::from_size((100, 100).into());
    LayoutManager::float_window(&mut state, &window, rect);
    replay(&mut state, &mut replica);
    assert!(
        replica
            .windows
            .windows
            .iter()
            .find(|window| return window.id == id)
            .unwrap()
            .is_floating
    );

    let window_storage = state.core.ipc.events.windows.windows.as_ptr();
    let workspace_storage = state.core.ipc.events.workspaces.workspaces.as_ptr();
    for i in 0..100 {
        LayoutManager::move_floating(
            &mut state,
            &window,
            Rectangle::new((i, i).into(), (100, 100).into()),
        );
        LayoutManager::tick(&mut state);
        assert!(replay(&mut state, &mut replica).is_empty());
        assert_eq!(
            state.core.ipc.events.windows.windows.as_ptr(),
            window_storage
        );
        assert_eq!(
            state.core.ipc.events.workspaces.workspaces.as_ptr(),
            workspace_storage
        );
    }

    LayoutManager::assign_output(&mut state, &window, second);
    replay(&mut state, &mut replica);
    let snapshot = replica
        .windows
        .windows
        .iter()
        .find(|window| return window.id == id)
        .unwrap();
    assert_eq!(snapshot.output.as_deref(), Some("second"));
    assert_eq!(snapshot.workspace, Some(1));
}

#[test]
fn workspace_switches_and_output_configuration_replay_to_live_state() {
    use smithay::output::Mode;

    let (_event_loop, _display, mut state) = headless();
    let mut replica = EventStreamState::default();
    replay(&mut state, &mut replica);
    LayoutManager::focus_workspace(&mut state, 3);
    let changes = replay(&mut state, &mut replica);
    assert!(matches!(
        changes.as_slice(),
        [Event::WorkspacesChanged { .. }]
    ));
    assert_eq!(replica.active_workspace().unwrap().index, 3);
    // Only layout categories were invalidated; the output cache is retained.
    let output_storage = state.core.ipc.events.outputs.outputs["headless"]
        .name
        .as_ptr();
    LayoutManager::move_workspace(&mut state, -1);
    replay(&mut state, &mut replica);
    assert_eq!(replica.active_workspace().unwrap().index, 2);
    assert_eq!(
        state.core.ipc.events.outputs.outputs["headless"]
            .name
            .as_ptr(),
        output_storage
    );

    let output = state.core.space.outputs().next().unwrap().clone();
    output.add_mode(Mode {
        size: (1280, 720).into(),
        refresh: 60_000,
    });
    // Backends invalidate the advertised mode list even before a modeset.
    state.core.ipc.invalidation.outputs();
    assert!(matches!(
        replay(&mut state, &mut replica).as_slice(),
        [Event::OutputChanged { .. }]
    ));
    assert!(
        replica.outputs.outputs["headless"]
            .modes
            .iter()
            .any(|mode| return mode.width == 1280 && mode.height == 720)
    );

    for action in [
        OutputAction::Scale(1.5),
        OutputAction::Position { x: 64, y: 32 },
        OutputAction::Mode {
            width: 1280,
            height: 720,
            refresh: Some(60_000),
        },
    ] {
        crate::core::output::apply(&mut state, "headless", action);
        replay(&mut state, &mut replica);
    }
    assert_eq!(replica.outputs.outputs["headless"].scale, 1.5);
    assert_eq!(replica.outputs.outputs["headless"].position, (64, 32));
    let mode = replica.outputs.outputs["headless"]
        .current_mode
        .as_ref()
        .unwrap();
    assert_eq!((mode.width, mode.height), (1280, 720));
}

#[test]
fn resubscribing_after_unobserved_changes_rebuilds_the_baseline() {
    let (_event_loop, _display, mut state) = headless();
    resync(&mut state);
    LayoutManager::focus_workspace(&mut state, 4);
    // With no subscribers refresh must not consume pending invalidations.
    crate::core::ipc::refresh(&mut state);
    assert_eq!(state.core.ipc.events.workspaces.workspaces.len(), 1);
    resync(&mut state);
    assert_live(&state, &state.core.ipc.events);
    assert_eq!(state.core.ipc.events.active_workspace().unwrap().index, 4);
    assert!(diff(&mut state).is_empty());
}

#[test]
fn output_disappearance_and_reappearance_replay_in_order() {
    let (_event_loop, _display, mut state) = headless();
    let mut replica = EventStreamState::default();
    replay(&mut state, &mut replica);
    let output = state.core.space.outputs().next().unwrap().clone();
    state.core.space.unmap_output(&output);
    state.core.ipc.invalidation.outputs();
    let changes = replay(&mut state, &mut replica);
    assert!(matches!(
        changes.as_slice(),
        [Event::WorkspacesChanged { .. }, Event::OutputRemoved { .. }]
    ));
    state.core.space.map_output(&output, (0, 0));
    state.core.ipc.invalidation.outputs();
    let changes = replay(&mut state, &mut replica);
    assert!(matches!(
        changes.as_slice(),
        [Event::WorkspacesChanged { .. }, Event::OutputAdded { .. }]
    ));
}

fn sample_window(id: u64) -> Window {
    return Window {
        id,
        title: Some(format!("Window {id}")),
        app_id: Some("test".to_owned()),
        is_focused: false,
        is_floating: false,
        is_layout_managed: Some(true),
        is_minimized: false,
        is_maximized: false,
        fullscreen: None,
        output: Some("headless".to_owned()),
        workspace: Some(1),
    };
}

#[test]
fn metadata_and_minimized_flags_survive_narrow_event_replay() {
    let mut replica = EventStreamState::default();
    replica.windows.windows = vec![sample_window(1), sample_window(2)];
    let mut live = replica.windows.windows.clone();
    live[0].title = Some("changed while minimized".to_owned());
    live[0].app_id = Some("changed.app.id".to_owned());
    live[0].is_minimized = true;
    let mut changes = Vec::new();
    diff_windows(&replica.windows.windows, &live, &mut changes);
    assert!(matches!(
        changes.as_slice(),
        [Event::WindowOpenedOrChanged { .. }]
    ));
    for event in changes {
        assert!(replica.apply(event).is_none());
    }
    assert_eq!(replica.windows.windows, live);
}

#[test]
fn window_order_changes_use_a_snapshot_only_when_narrow_events_cannot_replay_it() {
    for (known_ids, live_ids, snapshot) in [
        (vec![1, 2, 3], vec![2, 3, 1], true),
        (vec![1, 2, 3], vec![1, 3], false),
        (vec![1, 2], vec![1, 2, 3], false),
        (vec![1, 2], vec![3, 1, 2], true),
    ] {
        let mut replica = EventStreamState::default();
        replica.windows.windows = known_ids.into_iter().map(sample_window).collect();
        let live = live_ids.into_iter().map(sample_window).collect::<Vec<_>>();
        let mut changes = Vec::new();
        diff_windows(&replica.windows.windows, &live, &mut changes);
        assert_eq!(
            changes
                .iter()
                .any(|event| return matches!(event, Event::WindowsChanged { .. })),
            snapshot
        );
        for event in changes {
            assert!(replica.apply(event).is_none());
        }
        assert_eq!(replica.windows.windows, live);
    }
}

#[test]
fn focus_uses_one_event_and_close_precedes_replacement_focus() {
    let mut known = vec![sample_window(1), sample_window(2)];
    known[0].is_focused = true;
    let mut live = known.clone();
    live[0].is_focused = false;
    live[1].is_focused = true;
    let mut changes = Vec::new();
    diff_windows(&known, &live, &mut changes);
    assert!(matches!(
        changes.as_slice(),
        [Event::WindowFocusChanged { id: Some(2) }]
    ));
    changes.clear();
    live.remove(0);
    diff_windows(&known, &live, &mut changes);
    assert!(matches!(
        changes.as_slice(),
        [
            Event::WindowClosed { id: 1 },
            Event::WindowFocusChanged { id: Some(2) }
        ]
    ));
}
