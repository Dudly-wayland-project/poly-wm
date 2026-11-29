# Window startup smoke test

Run from the repository root after `cargo build --workspace`:

```sh
python3 tools/window-smoke/smoke.py
```

The test starts a private software-rendered Weston, nests Poly in it, and maps
a controlled Wayland client using Kitty's startup pattern: a single-pixel
buffer scaled by `wp_viewporter`, followed by an equivalent shm buffer.
It captures actual pixels through `ext-image-copy-capture-v1` and checks
rounded corners, opacity, a custom window shader, fractional output scale,
and switching back to the single-pixel buffer. The maximum allowed channel
difference is one 8-bit quantization level at integer scale, accounting for
float color uniforms versus sampled UNORM8 textures. At fractional scale a
16-level tolerance also accommodates edge rasterization differences between
the 1x1 source and the full-size texture. Switching back must reproduce the
first single-pixel capture exactly in every case.

The protocol client also checks window-rule sizes in the very first configure:
both axes, width or height alone, client minimum/maximum hints, floating-layout
participants, logical sizes at fractional scale, and limits from the output
area and gap. It verifies that tiling slots override size rules, a reload does
not resize an existing floating window, and a new rule applies after unmapping
and remapping the same toplevel.

The original bug produces square, unshaded startup buffers because Smithay's
solid-color drawing path skips the texture shader override. This test holds
that startup buffer on screen until it has been captured, so it does not
depend on catching a brief flash from an actual Kitty process.

Requires Python 3, a C compiler, pkg-config, wayland-scanner, wayland-client and
wayland-protocols development files, Weston with the headless backend and kiosk
shell, and Mesa software EGL support. Pass `--poly /path/to/poly` to test a
different binary. Logs, captures and `results.json` are retained under the
printed `/tmp/opencode/poly-window-*` directory. This tests the nested GLES
rendering path; native DRM presentation and hardware-specific behavior require
a native session.
