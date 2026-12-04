//! Native frame geometry and maximize transitions against real xdg surfaces.

use std::io::Write;

use poly_config::{TitleBarMode, WindowRule};
use smithay::backend::renderer::utils::on_commit_buffer_handler;
use smithay::input::pointer::MotionEvent;
use smithay::backend::input::InputTime;
use smithay::reexports::wayland_server::Display;
use smithay::reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface};
use smithay::utils::SERIAL_COUNTER;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
use smithay::wayland::compositor::{BufferAssignment, RectangleKind, RegionAttributes, SurfaceAttributes};
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use smithay::wayland::single_pixel_buffer::SinglePixelBufferUserData;
use smithay::wayland::viewporter::ViewportCachedState;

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

fn pixel_buffer(display: &Display<State>, surface: &WlSurface) -> WlBuffer {
    return surface
        .client()
        .unwrap()
        .create_resource::<WlBuffer, _, State>(
            &display.handle(),
            1,
            SinglePixelBufferUserData {
                r: 0,
                g: 0,
                b: 0,
                a: u32::MAX,
            },
        )
        .unwrap();
}

fn surface_contents(
    display: &Display<State>,
    surface: &WlSurface,
    size: Size<i32, Logical>,
    geometry: Rectangle<i32, Logical>,
) {
    let buffer = pixel_buffer(display, surface);
    with_states(surface, |states| {
        let mut attributes = states.cached_state.get::<SurfaceAttributes>();
        let current = attributes.current();
        current.buffer = Some(BufferAssignment::NewBuffer(buffer));
        current.input_region = Some(RegionAttributes {
            rects: vec![(RectangleKind::Add, geometry)],
        });
        states
            .cached_state
            .get::<ViewportCachedState>()
            .current()
            .dst = Some(size);
        states
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry = Some(geometry);
    });
    on_commit_buffer_handler::<State>(surface);
}

#[test]
fn inset_client_geometry_keeps_input_aligned_with_and_without_a_native_bar() {
    for (mode, decoration) in [
        (TitleBarMode::Forced, None),
        (TitleBarMode::On, None),
        (TitleBarMode::Negotiated, None),
        (TitleBarMode::Negotiated, Some(Mode::ServerSide)),
        (TitleBarMode::Off, None),
    ] {
        let (_event_loop, mut display, mut state) = headless();
        state.core.config.window_rules.push(WindowRule {
            float: Some(true),
            ..Default::default()
        });
        enable(&mut state, mode);
        let (_peer, window) = unmapped_window(&mut display, &mut state);
        if let Some(mode) = decoration {
            XdgDecorationHandler::request_mode(
                &mut state,
                window.toplevel().unwrap().clone(),
                mode,
            );
        }
        let root = window.toplevel().unwrap().wl_surface().clone();
        // Firefox reports these shadow insets with its client-drawn header bar.
        let geometry = area(24, 21, 400, 300);
        surface_contents(&display, &root, (432, 348).into(), geometry);
        window.on_commit();
        assert_eq!(window.geometry(), geometry);
        let id = LayoutManager::map_window(&mut state, &window, &root);
        let height = state.core.layout.windows[&id].title_bar_height();
        LayoutManager::move_floating(&mut state, &window, area(100, 120, 400, 300 + height));
        settle(&mut state);
        let origin = state.core.space.element_location(&window).unwrap();
        assert_eq!(origin, (100, 120 + height).into());
        // Clients can change their shadow insets after decoration negotiation.
        for geometry in [geometry, area(0, 0, 400, 300), area(20, 40, 400, 300)] {
            surface_contents(&display, &root, (432, 348).into(), geometry);
            window.on_commit();
            assert_eq!(window.geometry(), geometry);
            let surface_origin = (origin - geometry.loc).to_f64();
            for point in [(8.5, 8.5), (391.5, 8.5), (8.5, 291.5), (391.5, 291.5)] {
                let point = Point::from(point);
                let location = origin.to_f64() + point;
                let (surface, actual_origin) = state.core.surface_under(location).unwrap();
                assert_eq!(surface, root);
                assert_eq!(actual_origin, surface_origin);
                assert_eq!(location - actual_origin, geometry.loc.to_f64() + point);
            }
            if height > 0 {
                let location = Point::from((180.0, 134.0));
                assert!(
                    matches!(input::window_at(&state.core, location).unwrap().target,
                    Target::Frame { id: hit, .. } if hit == id)
                );
            }
        }
    }
}

#[test]
fn inset_client_subsurfaces_keep_their_own_input_origin() {
    use smithay::reexports::wayland_server::protocol::{
        wl_compositor::WlCompositor, wl_subcompositor::WlSubcompositor,
    };
    use smithay::wayland::GlobalData;
    use smithay::wayland::compositor::SubsurfaceCachedState;

    let (_event_loop, mut display, mut state) = headless();
    state.core.config.window_rules.push(WindowRule {
        float: Some(true),
        ..Default::default()
    });
    enable(&mut state, TitleBarMode::Forced);
    let (mut peer, window) = unmapped_window(&mut display, &mut state);
    let root = window.toplevel().unwrap().wl_surface().clone();
    surface_contents(&display, &root, (432, 348).into(), area(12, 24, 400, 300));
    let client = root.client().unwrap();
    let handle = display.handle();
    let compositor = client
        .create_resource::<WlCompositor, _, State>(&handle, 4, GlobalData)
        .unwrap();
    let subcompositor = client
        .create_resource::<WlSubcompositor, _, State>(&handle, 1, GlobalData)
        .unwrap();
    let words = [
        compositor.id().protocol_id(),
        12 << 16,
        5, // create_surface
        subcompositor.id().protocol_id(),
        (20 << 16) | 1,
        6,
        5,
        2, // get_subsurface
    ];
    peer.write_all(
        &words
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    display.dispatch_clients(&mut state).unwrap();
    let child = client
        .object_from_protocol_id::<WlSurface>(&handle, 5)
        .unwrap();
    with_states(&child, |states| {
        states
            .cached_state
            .get::<SubsurfaceCachedState>()
            .current()
            .location = (70, 40).into();
    });
    surface_contents(&display, &child, (100, 80).into(), area(0, 0, 100, 80));
    on_commit_buffer_handler::<State>(&root);
    window.on_commit();
    LayoutManager::map_window(&mut state, &window, &root);
    LayoutManager::move_floating(&mut state, &window, area(100, 120, 400, 328));
    settle(&mut state);
    let location = Point::from((166.5, 172.5));
    let (surface, origin) = state.core.surface_under(location).unwrap();
    assert_eq!(surface, child);
    assert_eq!(origin, (158.0, 164.0).into());
    assert_eq!(location - origin, (8.5, 8.5).into());
}

#[test]
fn inset_popup_coordinates_and_frame_overlap_keep_the_popup_input_origin() {
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_wm_base::XdgWmBase;
    use smithay::reexports::wayland_server::protocol::wl_compositor::WlCompositor;
    use smithay::wayland::GlobalData;
    use smithay::wayland::shell::xdg::XdgWmBaseUserData;

    let (_event_loop, mut display, mut state) = headless();
    state.core.config.window_rules.push(WindowRule {
        float: Some(true),
        ..Default::default()
    });
    enable(&mut state, TitleBarMode::Forced);
    let (mut peer, window) = unmapped_window(&mut display, &mut state);
    let root = window.toplevel().unwrap().wl_surface().clone();
    surface_contents(&display, &root, (432, 348).into(), area(12, 24, 400, 300));
    window.on_commit();
    LayoutManager::map_window(&mut state, &window, &root);
    LayoutManager::move_floating(&mut state, &window, area(100, 120, 400, 328));
    settle(&mut state);
    let client = root.client().unwrap();
    let handle = display.handle();
    let compositor = client
        .create_resource::<WlCompositor, _, State>(&handle, 4, GlobalData)
        .unwrap();
    let shell = client
        .create_resource::<XdgWmBase, _, State>(&handle, 1, XdgWmBaseUserData::default())
        .unwrap();
    // Reuse the parent's xdg_surface (3); create a popup with client ids 5..8.
    let words = [
        compositor.id().protocol_id(),
        12 << 16,
        5, // create_surface
        shell.id().protocol_id(),
        (12 << 16) | 1,
        6, // create_positioner
        6,
        (16 << 16) | 1,
        160,
        80, // set_size
        6,
        (24 << 16) | 2,
        70,
        40,
        1,
        1, // set_anchor_rect
        shell.id().protocol_id(),
        (16 << 16) | 2,
        7,
        5, // get_xdg_surface
        7,
        (20 << 16) | 2,
        8,
        3,
        6, // get_popup
    ];
    peer.write_all(
        &words
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    display.dispatch_clients(&mut state).unwrap();
    let popup = state
        .core
        .xdg_shell_state
        .popup_surfaces()
        .last()
        .unwrap()
        .clone();
    popup.with_pending_state(|pending| pending.geometry = area(70, -20, 160, 80));
    let serial = popup.send_configure().unwrap();
    let buffer = pixel_buffer(&display, popup.wl_surface());
    // A buffer commit is required for the acked popup position to take effect.
    let words = [
        7,
        (12 << 16) | 4,
        u32::from(serial), // ack_configure
        5,
        (20 << 16) | 1,
        buffer.id().protocol_id(),
        0,
        0, // attach
        5,
        (8 << 16) | 6, // commit
    ];
    peer.write_all(
        &words
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    display.dispatch_clients(&mut state).unwrap();
    popup.with_committed_state(|current| {
        assert_eq!(current.unwrap().geometry, area(70, -20, 160, 80));
    });
    surface_contents(
        &display,
        popup.wl_surface(),
        (170, 94).into(),
        area(5, 7, 160, 80),
    );
    // The popup content starts at (170, 128), inside the native bar vertically.
    for (location, point) in [
        ((180.5, 134.5), (15.5, 13.5)),
        ((320.5, 200.5), (155.5, 79.5)),
    ] {
        let location = Point::from(location);
        let (surface, origin) = state.core.surface_under(location).unwrap();
        assert_eq!(&surface, popup.wl_surface());
        assert_eq!(origin, (165.0, 121.0).into());
        assert_eq!(location - origin, point.into());
    }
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
