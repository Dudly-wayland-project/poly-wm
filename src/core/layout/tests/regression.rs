//! Geometry and script-context regressions for the allocation-light paths.

use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU64, Ordering};

use smithay::reexports::wayland_server::Display;

use super::*;
use crate::core::test_support::{headless, mapped_window};

pub(super) fn map_windows(
    display: &mut Display<State>,
    state: &mut State,
    count: usize,
) -> (Vec<UnixStream>, Vec<u64>) {
    let mut peers = Vec::new();
    let mut ids = Vec::new();
    for _ in 0..count {
        let (peer, window) = mapped_window(display, state);
        peers.push(peer);
        ids.push(state.core.layout.by_window(&window).unwrap().id);
    }
    return (peers, ids);
}

pub(super) fn load_programs(source: &str) -> LayoutPrograms {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let base = std::path::Path::new("/tmp/opencode");
    let base = if base.is_dir() {
        base.to_path_buf()
    } else {
        std::env::temp_dir()
    };
    let directory = base.join(format!(
        "poly-layout-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("config.js");
    std::fs::write(&path, source).unwrap();
    let loaded = poly_config::load_file(&path);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(directory).unwrap();
    loaded.config.unwrap();
    return loaded.layout_programs.unwrap();
}

fn arrange(state: &mut State) -> HashMap<u64, Rectangle<i32, Logical>> {
    let output = state.core.space.outputs().next().unwrap().clone();
    let area = LayoutManager::layout_area(state, &output).unwrap();
    let output_rect = LayoutManager::output_rect(state, &output).unwrap();
    return LayoutManager::workspace_desired(
        state,
        &output,
        0,
        area,
        output_rect,
        Instant::now(),
        None,
    );
}

#[test]
fn native_columns_preserve_membership_fullscreen_and_floating_geometry() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 6);
    let output = state.core.space.outputs().next().unwrap().clone();
    let workspace = state.core.layout.outputs.get_mut(&output).unwrap().ws_mut();
    workspace.tiled = ids[..5].to_vec();
    workspace.floating = vec![ids[5]];
    state
        .core
        .layout
        .windows
        .get_mut(&ids[1])
        .unwrap()
        .minimized = true;
    state
        .core
        .layout
        .windows
        .get_mut(&ids[2])
        .unwrap()
        .fullscreen = Some(FullscreenMode::Fullscreen);
    state
        .core
        .layout
        .windows
        .get_mut(&ids[3])
        .unwrap()
        .fullscreen = Some(FullscreenMode::Windowed);
    let floating = area(60, 70, 300, 200);
    let managed = state.core.layout.windows.get_mut(&ids[5]).unwrap();
    managed.layout_managed = false;
    managed.floating_rect = floating;

    let work_area = LayoutManager::layout_area(&state, &output).unwrap();
    let mut expected = column_layout(
        &[ids[0], ids[2], ids[3], ids[4]],
        &[ids[2]],
        work_area,
        state.core.config.general.gap,
    );
    expected.insert(ids[2], LayoutManager::output_rect(&state, &output).unwrap());
    expected.insert(ids[5], floating);
    assert_eq!(arrange(&mut state), expected);
}

#[test]
fn script_context_retains_metadata_hints_and_global_focus() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 4);
    let output = state.core.space.outputs().next().unwrap().clone();
    let workspace = state.core.layout.outputs.get_mut(&output).unwrap().ws_mut();
    workspace.tiled = ids[..3].to_vec();
    workspace.floating = vec![ids[3]];
    state
        .core
        .layout
        .windows
        .get_mut(&ids[1])
        .unwrap()
        .minimized = true;
    state
        .core
        .layout
        .windows
        .get_mut(&ids[2])
        .unwrap()
        .fullscreen = Some(FullscreenMode::Fullscreen);
    state
        .core
        .layout
        .windows
        .get_mut(&ids[3])
        .unwrap()
        .layout_managed = false;
    let window = &state.core.layout.windows[&ids[0]];
    with_states(&window.root, |states| {
        let data = states.data_map.get::<XdgToplevelSurfaceData>().unwrap();
        let mut data = data.lock().unwrap();
        data.title = Some("layout metadata".to_owned());
        data.app_id = Some("org.poly.layout-test".to_owned());
        drop(data);
        let mut cached = states.cached_state.get::<SurfaceCachedState>();
        let cached = cached.current();
        cached.min_size = (100, 80).into();
        cached.max_size = (900, 700).into();
    });
    let now = Instant::now();
    let input = state
        .core
        .layout
        .workspace_layout_input(&output, 0)
        .unwrap();
    let area = LayoutManager::layout_area(&state, &output).unwrap();
    let context = state
        .core
        .layout
        .workspace_context(&output, area, now, Some(ids[3]), &input);
    assert_eq!(input.tiled, vec![ids[0], ids[2]]);
    assert_eq!(context.workspace, input.workspace);
    assert_ne!(context.workspace.id, 0);
    assert_eq!(context.workspace.index, 1);
    assert_eq!(context.focused, Some(ids[3]));
    assert_eq!(context.floating, vec![ids[3]]);
    assert_eq!(context.fullscreen, vec![ids[2]]);
    assert_eq!(context.output.name, "headless");
    assert_eq!(context.output.work_area, to_layout_rect(area));
    assert_eq!(context.output.width, area.size.w);
    assert_eq!(context.output.height, area.size.h);
    assert_eq!(
        context.output.scale,
        output.current_scale().fractional_scale()
    );
    assert_eq!(context.windows.len(), 1);
    let entry = &context.windows[0];
    assert_eq!(entry.id, ids[0]);
    assert_eq!(entry.title.as_deref(), Some("layout metadata"));
    assert_eq!(entry.app_id.as_deref(), Some("org.poly.layout-test"));
    assert_eq!(entry.min_size, (100, 80));
    assert_eq!(entry.max_size, (900, 700));
    assert_eq!(entry.rect, to_layout_rect(window.rect_at(now)));
    assert!(!entry.focused);
}

#[test]
fn partial_script_falls_back_to_the_whole_workspace_columns() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 3);
    let output = state.core.space.outputs().next().unwrap().clone();
    let area = LayoutManager::layout_area(&state, &output).unwrap();
    let mut expected = column_layout(&ids, &[], area, state.core.config.general.gap);
    expected.insert(ids[0], super::area(17, 29, 321, 234));
    state.core.layout.programs = Some(load_programs(
        r#"layout("partial", ctx => ({[ctx.windows[0].id]: {x:17, y:29, w:321, h:234}}));"#,
    ));
    state
        .core
        .layout
        .outputs
        .get_mut(&output)
        .unwrap()
        .ws_mut()
        .layout = "partial".to_owned();
    assert_eq!(arrange(&mut state), expected);
    assert_eq!(state.core.layout.warned.len(), 2);
    assert_eq!(arrange(&mut state), expected);
    assert_eq!(state.core.layout.warned.len(), 2);
}

#[test]
fn script_fullscreen_policy_and_failure_keep_existing_fallbacks() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 2);
    let output = state.core.space.outputs().next().unwrap().clone();
    state
        .core
        .layout
        .windows
        .get_mut(&ids[1])
        .unwrap()
        .fullscreen = Some(FullscreenMode::Fullscreen);
    state.core.layout.programs = Some(load_programs(&format!(
        r#"
        const arrange = ctx => ({{
            [ctx.windows[0].id]: {{x:17, y:29, w:321, h:234}},
            [{}]: {{x:41, y:53, w:456, h:345}}
        }});
        layout("plain", arrange);
        layout("custom", {{arrange, handles_fullscreen: true}});
        layout("broken", ctx => {{throw new Error("expected failure");}});
        "#,
        ids[1]
    )));
    for (name, expected_fullscreen) in [
        (
            "plain",
            LayoutManager::output_rect(&state, &output).unwrap(),
        ),
        ("custom", area(41, 53, 456, 345)),
    ] {
        state
            .core
            .layout
            .outputs
            .get_mut(&output)
            .unwrap()
            .ws_mut()
            .layout = name.to_owned();
        assert_eq!(
            arrange(&mut state),
            HashMap::from([
                (ids[0], area(17, 29, 321, 234)),
                (ids[1], expected_fullscreen)
            ])
        );
    }
    assert!(state.core.layout.warned.is_empty());
    state
        .core
        .layout
        .outputs
        .get_mut(&output)
        .unwrap()
        .ws_mut()
        .layout = "broken".to_owned();
    let fallback = arrange(&mut state);
    assert_eq!(
        fallback[&ids[0]],
        LayoutManager::layout_area(&state, &output).unwrap()
    );
    assert_eq!(
        fallback[&ids[1]],
        LayoutManager::output_rect(&state, &output).unwrap()
    );
    assert_eq!(state.core.layout.warned.len(), 1);
    assert_eq!(arrange(&mut state), fallback);
    assert_eq!(state.core.layout.warned.len(), 1);
}

#[test]
fn a_script_named_columns_keeps_arrange_insert_and_action_contexts() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 2);
    let output = state.core.space.outputs().next().unwrap().clone();
    state.core.layout.programs = Some(load_programs(
        r#"
        function check(ctx) {
            if (ctx.windows.length !== 2 || ctx.workspace.index !== 1 ||
                ctx.workspace.id < 1 || ctx.output.name !== "headless") throw new Error("bad context");
        }
        layout("columns", {
            arrange(ctx) {
                check(ctx);
                const out = {};
                for (const w of ctx.windows) out[w.id] = {x:17, y:29, w:321, h:234};
                return out;
            },
            insert(ctx, window) { check(ctx); return window.id === 99 ? 1 : 2; },
            actions: {reverse(ctx) { check(ctx); return {order: ctx.windows.map(w => w.id).reverse()}; }}
        });
        "#,
    ));
    assert!(
        arrange(&mut state)
            .values()
            .all(|rect| return *rect == area(17, 29, 321, 234))
    );
    let entry = LayoutWindow {
        id: 99,
        app_id: None,
        title: None,
        focused: false,
        rect: to_layout_rect(area(0, 0, 100, 100)),
        min_size: (0, 0),
        max_size: (0, 0),
    };
    assert_eq!(
        LayoutManager::insert_position(&state, &output, &entry),
        Some(0)
    );
    LayoutManager::run_layout_action(&mut state, "reverse", &[]);
    assert_eq!(
        state.core.layout.outputs[&output].ws().tiled,
        vec![ids[1], ids[0]]
    );
}

#[test]
fn shared_workspace_view_preserves_projection_and_stacking_during_a_slide() {
    let (_event_loop, mut display, mut state) = headless();
    let (_peers, ids) = map_windows(&mut display, &mut state, 4);
    let output = state.core.space.outputs().next().unwrap().clone();
    let now = Instant::now();
    let layout = state.core.layout.outputs.get_mut(&output).unwrap();
    layout.workspaces[0].tiled = vec![ids[0], ids[3]];
    layout.workspaces[0].floating = vec![ids[2]];
    layout.workspaces.push(Workspace {
        tiled: vec![ids[1]],
        layout: "columns".to_owned(),
        ..Default::default()
    });
    layout.active = 1;
    layout.switch = Some(WorkspaceSwitch {
        from: 0.0,
        to: 1.0,
        started: now,
        spec: AnimationSpec {
            duration: Duration::from_millis(200),
            curve: poly_config::AnimationCurve::Linear,
        },
    });
    state
        .core
        .layout
        .windows
        .get_mut(&ids[2])
        .unwrap()
        .layout_managed = false;
    state
        .core
        .layout
        .windows
        .get_mut(&ids[3])
        .unwrap()
        .minimized = true;
    let now = now + Duration::from_millis(100);
    let geometry = state.core.space.output_geometry(&output).unwrap();
    let view = state.core.layout.view(&output, geometry, now);
    let placed = state
        .core
        .layout
        .windows_on_output(&output, &view, now, &state.core.space);
    assert_eq!(
        placed
            .iter()
            .map(|p| return p.managed.id)
            .collect::<Vec<_>>(),
        vec![ids[0], ids[1], ids[2]]
    );
    for (placed, workspace) in placed.iter().zip([0, 1, 0]) {
        assert_eq!(
            placed.rect,
            view.project(workspace, placed.managed.rect_at(now))
                .unwrap()
        );
        assert_eq!(placed.card, view.cards[workspace].rect);
    }
    assert!(view.cards[0].rect.loc.y < geometry.loc.y);
    assert!(view.cards[1].rect.loc.y > geometry.loc.y);
}
