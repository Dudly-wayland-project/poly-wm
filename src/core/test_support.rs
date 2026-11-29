//! Real Smithay surfaces without an external client or display session.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use poly_config::{Config, ConfigSource, ModKey};
use smithay::desktop::Window;
use smithay::reexports::calloop::EventLoop;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_wm_base::XdgWmBase;
use smithay::reexports::wayland_server::protocol::{
    wl_compositor::WlCompositor, wl_surface::WlSurface,
};
use smithay::reexports::wayland_server::{Display, Resource as _};
use smithay::wayland::GlobalData;
use smithay::wayland::shell::xdg::XdgWmBaseUserData;

use crate::backend::{Backend, headless::Headless};
use crate::core::Core;
use crate::core::display::ClientState;
use crate::core::layout::LayoutManager;
use crate::state::State;

/// Load real scripted layouts through the normal configuration parser.
pub(crate) fn load_programs(source: &str) -> poly_config::LayoutPrograms {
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

/// Keep the event loop and display alive for the state's protocol globals.
pub(crate) fn headless() -> (EventLoop<'static, State>, Display<State>, State) {
    let event_loop = EventLoop::try_new().unwrap();
    let display = Display::new().unwrap();
    let mut core = Core::new(
        &event_loop,
        display.handle(),
        Config::default(),
        None,
        ConfigSource::Default(None),
        ModKey::Super,
    )
    .unwrap();
    let backend = Backend::Headless(Headless::new(&mut core).unwrap());
    return (
        event_loop,
        display,
        State {
            backend,
            core,
            capture: crate::core::capture::CaptureState::new(),
        },
    );
}

/// Construct and map one xdg-toplevel through Smithay's normal request handlers.
///
/// Only the three construction requests need a wire client here. The returned
/// socket keeps its resources alive while tests exercise layout mutations.
pub(crate) fn mapped_window(
    display: &mut Display<State>,
    state: &mut State,
) -> (UnixStream, Window) {
    let (peer, window) = unmapped_window(display, state);
    let root = window.toplevel().unwrap().wl_surface().clone();
    LayoutManager::map_window(state, &window, &root);
    return (peer, window);
}

/// Construct an xdg-toplevel before its first commit or configure handshake.
pub(crate) fn unmapped_window(
    display: &mut Display<State>,
    state: &mut State,
) -> (UnixStream, Window) {
    let (server, mut peer) = UnixStream::pair().unwrap();
    let mut handle = display.handle();
    let client = handle
        .insert_client(server, Arc::new(ClientState::default()))
        .unwrap();
    let compositor = client
        .create_resource::<WlCompositor, _, State>(&handle, 4, GlobalData)
        .unwrap();
    let shell = client
        .create_resource::<XdgWmBase, _, State>(&handle, 1, XdgWmBaseUserData::default())
        .unwrap();

    // Fixed client ids: wl_display is 1, the surface is 2, xdg_surface is 3,
    // xdg_toplevel is 4. The two server-created objects use the server id range.
    // Requests are native-endian Wayland words: sender, byte-size/opcode, args.
    let words = [
        compositor.id().protocol_id(),
        (12 << 16),
        2, // create_surface
        shell.id().protocol_id(),
        (16 << 16) | 2,
        3,
        2, // get_xdg_surface
        3,
        (12 << 16) | 1,
        4, // get_toplevel
    ];
    let bytes = words
        .into_iter()
        .flat_map(u32::to_ne_bytes)
        .collect::<Vec<_>>();
    peer.write_all(&bytes).unwrap();
    display.dispatch_clients(state).unwrap();
    let root = client
        .object_from_protocol_id::<WlSurface>(&handle, 2)
        .unwrap();
    let window = state.core.unmapped_windows[&root].window.clone();
    return (peer, window);
}
