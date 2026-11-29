# Poly

Poly is a Wayland compositor for Linux, written in Rust on top of
[Smithay](https://github.com/Smithay/smithay). Its window layouts are JavaScript
functions: a layout receives an output's work area and the windows on a
workspace, and returns a rectangle for each window. Window management,
rendering, input and protocol handling stay in Rust; only placement policy is
scripted.

Poly runs natively on DRM/KMS through libseat and libinput, nested inside
another Wayland or X11 session through winit, or headless for tests. The
configuration is a JavaScript file that is watched and reloaded as it is edited.

> [!IMPORTANT]
> Poly is young and evolving. It is usable today, but configuration keys, the
> layout API, action names and behavior may change between releases. The
> defaults are opinions, not stability promises.

## Features

- **Layouts in JavaScript.** Per-workspace tiling and floating layouts,
  layout-specific actions and keybinds, insert hooks, live reload, and a
  built-in column fallback when a script fails. See
  [Layouts](docs/config.md#layouts) and the
  [examples](docs/examples/).
- **Window management.** Per-output workspace stacks, directional focus,
  moving and swapping windows, minimize and restore, independent floating
  windows, compositor-managed and client fullscreen, plus window and layer
  rules.
- **Visuals.** Rounded corners, borders, shadows, Kawase blur with an xray
  mode and client blur regions, animations, opacity, per-window GLSL shaders
  and cursor themes.
- **Displays.** Fractional scaling, mode/transform/position control,
  automatic variable refresh rate, direct scan-out of fullscreen windows,
  opt-in overlay planes, and presentation timings with frame metrics.
- **Input.** libinput device settings, xkb keyboard layouts, key, mouse,
  scroll and touchpad bindings, pointer gestures, tablets, input methods,
  virtual keyboards, relative pointers, pointer warping and shortcut
  inhibition.
- **Integration.** XWayland through `xwayland-satellite`, layer shell, session
  lock, idle notification and inhibition, xdg activation, foreign toplevels,
  data-control, screenshots and screencasts (`wlr-screencopy` and
  `ext-image-copy-capture`), desktop portal routing, and optional D-Bus
  notifications.
- **Control.** A JavaScript configuration with includes, validation and live
  reload; newline-delimited JSON IPC; `poly msg`, an event stream and runtime
  metrics.
- **Backends.** Native `udev` (DRM/KMS), nested `winit`, and `headless` for
  tests and CI.

## Documentation

| Guide | Contents |
| --- | --- |
| [Building from source](docs/building.md) | Prerequisites, native dependencies, build and run commands, troubleshooting. |
| [Installing from source](docs/installing.md) | User-local and system-wide installation, session launcher, display-manager entry, portals. |
| [Configuration reference](docs/config.md) | Every configuration key, keybind and action, layout API, window and layer rules. |
| [IPC protocol](docs/ipc.md) | Socket discovery, request and reply types, event stream, `poly msg`. |
| [Examples](docs/examples/) | Complete `scrolling.js` and `floating.js` layouts. |
| [Contributing](CONTRIBUTING.md) | Development setup, tests, code style, project layout and commit rules. |
| [Scope](SCOPE.md) | What the project takes on, what it declines, and how requests are judged. |
| [AGENTS.md](AGENTS.md) | The full engineering guide, including architecture and subsystem invariants. |

## Protocol support

Poly advertises these Wayland globals. Every backend publishes one `wl_output`
per output, and the native and nested backends additionally expose
`zwp_linux_dmabuf_v1` with format feedback.

- **Core:** `wl_compositor`, `wl_subcompositor`, `wl_shm`, `wl_seat`,
  `wp_viewporter`, `wp_presentation`, `wp_single_pixel_buffer_manager_v1`,
  `wp_fractional_scale_manager_v1`, `wp_alpha_modifier_v1`,
  `wp_commit_timing_manager_v1`, `wp_content_type_manager_v1`,
  `wp_cursor_shape_manager_v1`, `wp_fifo_manager_v1`, `wp_pointer_warp_v1`,
  `zwp_relative_pointer_manager_v1`, `zwp_pointer_gestures_v1`
- **Desktop:** `xdg_wm_base`, `xdg_activation_v1`, `xdg_system_bell_v1`,
  `xdg_toplevel_icon_manager_v1`, `xdg_toplevel_tag_manager_v1`,
  `zxdg_output_manager_v1`, `zxdg_exporter_v2`, `zxdg_importer_v2`,
  `zxdg_decoration_manager_v1`, `org_kde_kwin_server_decoration_manager`,
  `zwlr_layer_shell_v1`, `ext_foreign_toplevel_list_v1`,
  `ext_background_effect_manager_v1`
- **Clipboard:** `wl_data_device_manager`,
  `zwp_primary_selection_device_manager_v1`, `zwlr_data_control_manager_v1`,
  `ext_data_control_manager_v1`
- **Input:** `zwp_keyboard_shortcuts_inhibit_manager_v1`,
  `zwp_text_input_manager_v3`, `zwp_input_method_manager_v2`,
  `zwp_virtual_keyboard_manager_v1`, `zwp_tablet_manager_v2`
- **Session and idle:** `ext_session_lock_manager_v1`, `ext_idle_notifier_v1`,
  `zwp_idle_inhibit_manager_v1`
- **Capture:** `zwlr_screencopy_manager_v1`,
  `ext_image_copy_capture_manager_v1`,
  `ext_output_image_capture_source_manager_v1`

## Acknowledgements

Poly would not exist without these projects. Thank you to their authors and
contributors.

| Project | Contribution | License |
| --- | --- | --- |
| [Smithay](https://github.com/Smithay/smithay) | The compositor framework, protocol implementations, and the DRM, EGL, libinput and winit backends. Parts of `anvil` informed Poly's backends and cursor handling. | MIT |
| [niri](https://github.com/YaLTeR/niri) | Many modules are ported or adapted from niri: layout state, redraw plumbing, render helpers, IPC, XWayland and protocol handlers. Its scrolling layout and animations also inspired Poly's. | GPL-3.0-or-later |
| [smallvil](https://github.com/Smithay/smithay/tree/master/smallvil) | The initial compositor skeleton and display setup. | MIT |
| [Hyprland](https://github.com/hyprwm/Hyprland) | Inspiration for the blur and shader design. | BSD-3-Clause |
| [QuickJS](https://github.com/quickjs-ng/quickjs) / [rquickjs](https://github.com/DelSkayn/rquickjs) | The JavaScript engine that evaluates configuration and layout scripts. | MIT |
| [David Hoskins](https://www.shadertoy.com/view/4djSRW) | The `poly_hash12` noise hash used by the blur shaders. | MIT |

Ported files keep their original copyright headers, and [NOTICE](NOTICE)
records each source file and license.

## License

Poly is licensed under **GPL-3.0-or-later**. See [LICENSE](LICENSE) and
[NOTICE](NOTICE).
