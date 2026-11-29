//! Native frame geometry and maximize transitions against real xdg surfaces.

use poly_config::{TitleBarMode, WindowRule};
use smithay::input::pointer::MotionEvent;
use smithay::backend::input::InputTime;
use smithay::utils::SERIAL_COUNTER;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;

use super::*;
use crate::core::test_support::{headless, mapped_window, unmapped_window};
use crate::core::titlebar::input::{self, Target};

fn enable(state: &mut State, mode: TitleBarMode) {
    let mut config = state.core.config.clone();
    config.general.title_bar.mode = mode;
    config.general.animations.enable = false;
    state.core.layout.set_config(&config, None);
    state.core.config = config;
    LayoutManager::relayout(state);
    settle(state);
}

fn settle(state: &mut State) {
    if let Some(pending) = state.core.layout.pending.take() {
        for window in state.core.layout.windows.values_mut() {
            window.pending = None;
        }
        apply_targets(state, pending.targets, Instant::now());
    }
    sync_space(state);
}

fn move_pointer(state: &mut State, location: Point<f64, Logical>) {
    let pointer = state.core.seat.get_pointer().unwrap();
    let under = state.core.surface_under(location);
    pointer.motion(
        state,
        under,
        &MotionEvent {
            location,
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::from_millis(0),
        },
    );
    input::motion(state);
}

#[test]
fn first_configure_and_space_separate_content_from_outer_allocation() {
    let (_event_loop, mut display, mut state) = headless();
    enable(&mut state, TitleBarMode::Forced);
    let (_peer, window) = unmapped_window(&mut display, &mut state);
    let output = state.core.space.outputs().next().unwrap().clone();
    let area = LayoutManager::layout_area(&state, &output).unwrap();
    let height = state.core.config.general.title_bar.height;
    assert_eq!(
        LayoutManager::initial_size(&mut state, &window),
        Some((area.size.w, area.size.h - height).into())
    );
    let root = window.toplevel().unwrap().wl_surface().clone();
    let id = LayoutManager::map_window(&mut state, &window, &root);
    LayoutManager::relayout(&mut state);
    settle(&mut state);
    let managed = &state.core.layout.windows[&id];
    assert_eq!(managed.target_rect, area);
    assert_eq!(
        state.core.space.element_location(&window),
        Some(area.loc + Point::from((0, height)))
    );
    window.toplevel().unwrap().with_pending_state(|pending| {
        assert_eq!(
            pending.size,
            Some((area.size.w, area.size.h - height).into())
        );
    });
}

#[test]
fn floating_reload_and_negotiation_preserve_content_height() {
    let (_event_loop, mut display, mut state) = headless();
    state.core.config.window_rules.push(WindowRule {
        float: Some(true),
        ..Default::default()
    });
    enable(&mut state, TitleBarMode::Negotiated);
    let (_peer, window) = mapped_window(&mut display, &mut state);
    let id = state.core.layout.by_window(&window).unwrap().id;
    let original = area(80, 90, 400, 300);
    LayoutManager::move_floating(&mut state, &window, original);
    let toplevel = window.toplevel().unwrap().clone();
    for mode in [Mode::ServerSide, Mode::ClientSide, Mode::ServerSide] {
        XdgDecorationHandler::request_mode(&mut state, toplevel.clone(), mode);
        settle(&mut state);
        let managed = &state.core.layout.windows[&id];
        let extra = if mode == Mode::ServerSide { 28 } else { 0 };
        assert_eq!(managed.target_rect, area(80, 90, 400, 300 + extra));
        assert_eq!(
            managed.content_rect(managed.target_rect).size,
            original.size
        );
    }
    for mode in [TitleBarMode::Off, TitleBarMode::Forced, TitleBarMode::Off] {
        enable(&mut state, mode);
        let managed = &state.core.layout.windows[&id];
        assert_eq!(
            managed.content_rect(managed.target_rect).size,
            original.size
        );
        assert_eq!(managed.floating_rect.size, managed.target_rect.size);
    }
}

#[test]
fn maximize_restores_floating_geometry_and_tiled_membership() {
    let (_event_loop, mut display, mut state) = headless();
    enable(&mut state, TitleBarMode::Forced);
    let (_peer, window) = mapped_window(&mut display, &mut state);
    let id = state.core.layout.by_window(&window).unwrap().id;
    let output = state.core.space.outputs().next().unwrap().clone();
    LayoutManager::relayout(&mut state);
    settle(&mut state);
    let tiled_rect = state.core.layout.windows[&id].target_rect;
    let order = state.core.layout.outputs[&output].ws().tiled.clone();
    let work_area = LayoutManager::work_area(&state, &output).unwrap();
    for _ in 0..2 {
        assert!(LayoutManager::set_maximized(&mut state, id, true));
        settle(&mut state);
        assert_eq!(state.core.layout.windows[&id].target_rect, work_area);
        assert_eq!(state.core.layout.outputs[&output].ws().tiled, order);
        assert_eq!(state.core.layout.windows[&id].title_bar_height(), 28);
        window.toplevel().unwrap().with_pending_state(|pending| {
            assert!(pending.states.contains(ToplevelState::Maximized))
        });
        assert!(LayoutManager::set_maximized(&mut state, id, false));
        settle(&mut state);
        assert_eq!(state.core.layout.windows[&id].target_rect, tiled_rect);
    }
    LayoutManager::focus_window_id(&mut state, id);
    LayoutManager::toggle_floating(&mut state);
    let chosen = area(100, 120, 450, 328);
    LayoutManager::move_floating(&mut state, &window, chosen);
    assert!(LayoutManager::set_maximized(&mut state, id, true));
    settle(&mut state);
    assert_eq!(state.core.layout.windows[&id].floating_rect, chosen);
    set_fullscreen_mode(&mut state, id, Some(FullscreenMode::Fullscreen));
    LayoutManager::relayout(&mut state);
    settle(&mut state);
    assert_eq!(state.core.layout.windows[&id].title_bar_height(), 0);
    set_fullscreen_mode(&mut state, id, None);
    LayoutManager::relayout(&mut state);
    settle(&mut state);
    assert_eq!(state.core.layout.windows[&id].target_rect, work_area);
    assert!(LayoutManager::set_maximized(&mut state, id, false));
    settle(&mut state);
    assert_eq!(state.core.layout.windows[&id].target_rect, chosen);
}

#[test]
fn fixed_size_windows_decline_initial_and_later_maximize_requests() {
    let (_event_loop, mut display, mut state) = headless();
    enable(&mut state, TitleBarMode::Forced);
    let (_peer, window) = unmapped_window(&mut display, &mut state);
    let toplevel = window.toplevel().unwrap();
    with_states(toplevel.wl_surface(), |states| {
        let mut cached = states.cached_state.get::<SurfaceCachedState>();
        let current = cached.current();
        current.min_size = (320, 180).into();
        current.max_size = (320, 180).into();
    });
    toplevel.with_pending_state(|pending| pending.states.set(ToplevelState::Maximized));
    assert_eq!(LayoutManager::initial_size(&mut state, &window), None);
    let id = LayoutManager::map_window(&mut state, &window, toplevel.wl_surface());
    LayoutManager::relayout(&mut state);
    settle(&mut state);
    let managed = &state.core.layout.windows[&id];
    assert!(!managed.maximized);
    assert!(!managed.can_maximize());
    assert_eq!(managed.target_rect.size, (320, 208).into());
    assert!(!LayoutManager::set_maximized(&mut state, id, true));
    toplevel.with_pending_state(|pending| {
        assert!(!pending.states.contains(ToplevelState::Maximized));
    });
}

#[test]
fn frame_clicks_capture_target_and_require_a_matching_release() {
    let (_event_loop, mut display, mut state) = headless();
    enable(&mut state, TitleBarMode::Forced);
    let (_first_peer, first) = mapped_window(&mut display, &mut state);
    let (_second_peer, second) = mapped_window(&mut display, &mut state);
    LayoutManager::relayout(&mut state);
    settle(&mut state);
    let first_id = state.core.layout.by_window(&first).unwrap().id;
    let second_id = state.core.layout.by_window(&second).unwrap().id;
    let managed = state.core.layout.by_window(&first).unwrap();
    let geometry = crate::core::titlebar::BarGeometry::new(
        managed.target_rect.size.w,
        28,
        &managed.visuals.title_bar,
    );
    let (_, button_rect) = geometry
        .buttons
        .iter()
        .find(|(button, _)| return *button == poly_config::TitleBarButton::Minimize)
        .unwrap();
    let location = (managed.target_rect.loc + button_rect.loc).to_f64() + Point::from((5.0, 5.0));
    move_pointer(&mut state, location);
    assert!(
        matches!(input::window_at(&state.core, location).unwrap().target, Target::Frame { id, .. } if id == first_id)
    );
    assert!(state.core.surface_under(location).is_none());
    assert!(input::button(
        &mut state,
        0x110,
        true,
        SERIAL_COUNTER.next_serial()
    ));
    LayoutManager::focus_window_id(&mut state, second_id);
    assert!(input::button(
        &mut state,
        0x110,
        false,
        SERIAL_COUNTER.next_serial()
    ));
    assert!(state.core.layout.windows[&first_id].minimized);
    assert!(!state.core.layout.windows[&second_id].minimized);
    LayoutManager::restore_window(&mut state, first_id);
    settle(&mut state);
    move_pointer(&mut state, location);
    assert!(input::button(
        &mut state,
        0x110,
        true,
        SERIAL_COUNTER.next_serial()
    ));
    move_pointer(&mut state, (0.0, 0.0).into());
    assert!(input::button(
        &mut state,
        0x110,
        false,
        SERIAL_COUNTER.next_serial()
    ));
    assert!(!state.core.layout.windows[&first_id].minimized);
    // A disappearing target still owns its release.
    move_pointer(&mut state, location);
    assert!(input::button(
        &mut state,
        0x110,
        true,
        SERIAL_COUNTER.next_serial()
    ));
    let root = first.toplevel().unwrap().wl_surface().clone();
    LayoutManager::remove_window(&mut state, &root);
    state.core.titlebars.prune(&state.core.layout.window_ids());
    assert!(input::button(
        &mut state,
        0x110,
        false,
        SERIAL_COUNTER.next_serial()
    ));
}

#[test]
fn title_double_click_toggles_maximize_after_move_grab_ends() {
    let (_event_loop, mut display, mut state) = headless();
    enable(&mut state, TitleBarMode::Forced);
    let (_peer, window) = mapped_window(&mut display, &mut state);
    settle(&mut state);
    let managed = state.core.layout.by_window(&window).unwrap();
    let id = managed.id;
    let location = managed.target_rect.loc.to_f64() + Point::from((80.0, 14.0));
    move_pointer(&mut state, location);
    let serial = SERIAL_COUNTER.next_serial();
    assert!(input::button(&mut state, 0x110, true, serial));
    let pointer = state.core.seat.get_pointer().unwrap();
    pointer.unset_grab(&mut state, serial, InputTime::from_millis(1));
    // Exercise the second press at exactly the first click's captured clock.
    let first_click = state.core.titlebars.last_click.unwrap();
    state.core.titlebars.last_click = Some((id, Instant::now(), first_click.2));
    assert!(input::button(
        &mut state,
        0x110,
        true,
        SERIAL_COUNTER.next_serial()
    ));
    assert!(state.core.layout.windows[&id].maximized);
    assert!(!pointer.is_grabbed());
}

#[test]
fn floating_rules_describe_content_and_fit_the_whole_frame() {
    let (_event_loop, mut display, mut state) = headless();
    enable(&mut state, TitleBarMode::Forced);
    let (_peer, window) = unmapped_window(&mut display, &mut state);
    let output = state.core.space.outputs().next().unwrap().clone();
    let available = LayoutManager::layout_area(&state, &output).unwrap();
    for (width, height, expected) in [
        (Some(400), Some(300), (400, 300)),
        (Some(400), None, (400, 0)),
        (None, Some(300), (0, 300)),
        (
            Some(i32::MAX),
            Some(i32::MAX),
            (available.size.w, available.size.h - 28),
        ),
    ] {
        state.core.config.window_rules = vec![WindowRule {
            float: Some(true),
            size: Some(poly_config::WindowSize { width, height }),
            ..Default::default()
        }];
        assert_eq!(
            LayoutManager::initial_size(&mut state, &window),
            Some(expected.into())
        );
    }
    let root = window.toplevel().unwrap().wl_surface().clone();
    let id = LayoutManager::map_window(&mut state, &window, &root);
    assert_eq!(state.core.layout.windows[&id].target_rect, available);
    assert_eq!(
        state.core.layout.windows[&id]
            .content_rect(available)
            .size
            .h,
        available.size.h - 28
    );
}

#[test]
fn maximize_interrupts_geometry_owners_and_keeps_restore_memory() {
    for mode in ["move", "resize", "reorder"] {
        let (_event_loop, mut display, mut state) = headless();
        enable(&mut state, TitleBarMode::Forced);
        let (_peer, window) = mapped_window(&mut display, &mut state);
        let id = state.core.layout.by_window(&window).unwrap().id;
        LayoutManager::focus_window_id(&mut state, id);
        LayoutManager::toggle_floating(&mut state);
        let saved = area(61, 79, 333, 250);
        LayoutManager::move_floating(&mut state, &window, saved);
        let slot = if mode == "reorder" {
            LayoutManager::toggle_floating(&mut state);
            settle(&mut state);
            let slot = LayoutManager::tiled_slot(&state, &window).unwrap();
            assert!(LayoutManager::begin_tiled_reorder(&mut state, &window));
            Some(slot)
        } else if mode == "move" {
            assert!(LayoutManager::begin_floating_move(&mut state, &window));
            None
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
            None
        };
        assert!(LayoutManager::set_maximized(&mut state, id, true));
        settle(&mut state);
        let maximized = state.core.layout.windows[&id].target_rect;
        let stale = area(100, 100, 444, 333);
        LayoutManager::float_window(&mut state, &window, stale);
        LayoutManager::move_floating(&mut state, &window, stale);
        LayoutManager::resize_floating(&mut state, &window, stale);
        LayoutManager::cancel_resize(&mut state, &window, stale);
        LayoutManager::update_tiled_reorder(&mut state, &window, (150.0, 150.0).into(), stale);
        LayoutManager::finish_tiled_reorder(&mut state, &window);
        if let Some(slot) = slot {
            LayoutManager::cancel_tiled_reorder(&mut state, &window, &slot);
        }
        LayoutManager::finish_floating_move(&mut state, &window);
        let managed = &state.core.layout.windows[&id];
        assert_eq!(managed.target_rect, maximized);
        assert_eq!(managed.floating_rect, saved);
        assert!(!managed.moving && managed.resize.is_none() && managed.drag_rect.is_none());
        assert!(!LayoutManager::begin_floating_move(&mut state, &window));
        assert!(!LayoutManager::begin_tiled_reorder(&mut state, &window));
        assert!(!LayoutManager::begin_resize(
            &mut state,
            &window,
            stale,
            ResizeAnchor {
                fixed_right: false,
                fixed_bottom: false
            }
        ));
        LayoutManager::minimize_window(&mut state, id);
        LayoutManager::restore_window(&mut state, id);
        settle(&mut state);
        assert!(state.core.layout.windows[&id].maximized);
        assert_eq!(state.core.layout.windows[&id].target_rect, maximized);
        assert!(LayoutManager::set_maximized(&mut state, id, false));
        settle(&mut state);
        assert_eq!(state.core.layout.windows[&id].floating_rect, saved);
        if mode != "reorder" {
            assert_eq!(state.core.layout.windows[&id].target_rect, saved);
        }
    }
}

#[test]
fn maximized_tiled_windows_raise_without_changing_layout_order() {
    let (_event_loop, mut display, mut state) = headless();
    enable(&mut state, TitleBarMode::Forced);
    let (_first_peer, first) = mapped_window(&mut display, &mut state);
    let (_second_peer, second) = mapped_window(&mut display, &mut state);
    let ids = [
        state.core.layout.by_window(&first).unwrap().id,
        state.core.layout.by_window(&second).unwrap().id,
    ];
    let output = state.core.space.outputs().next().unwrap().clone();
    let order = state.core.layout.outputs[&output].ws().tiled.clone();
    for id in ids {
        assert!(LayoutManager::set_maximized(&mut state, id, true));
    }
    for id in [ids[1], ids[0], ids[1]] {
        LayoutManager::focus_window_id(&mut state, id);
        settle(&mut state);
        let top = state.core.space.elements().last().unwrap();
        assert_eq!(state.core.layout.by_window(top).unwrap().id, id);
        let area = state.core.space.output_geometry(&output).unwrap();
        let view = state.core.layout.view(&output, area, Instant::now());
        assert_eq!(
            state
                .core
                .layout
                .windows_on_output(&output, &view, Instant::now(), &state.core.space)
                .last()
                .unwrap()
                .managed
                .id,
            id
        );
        assert_eq!(state.core.layout.outputs[&output].ws().tiled, order);
    }
}
