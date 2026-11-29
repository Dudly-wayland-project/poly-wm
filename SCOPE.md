# Scope

Poly is a Wayland compositor built on [Smithay](https://github.com/Smithay/smithay), with window layouts written in JavaScript. It is built by people who use it, and the fastest way to make it worse is to grow it in every direction at once. This file records what the project takes on and what it declines, so a request gets a predictable answer instead of a case-by-case one.

Read [CONTRIBUTING.md](CONTRIBUTING.md) for the engineering principles behind these lines.

## In scope

- Bugs, crashes, regressions, and protocol misbehavior in anything Poly already does.
- Refinement of the surfaces that already exist: JavaScript layouts, per-output workspaces, window and layer rules, decorations, blur, shadows, animations, input handling, screen capture, IPC, and portal routing.
- Configuration keys that expose behavior Poly already implements, plus actions and IPC inspection output for state it already tracks.
- Wayland protocol support that real applications need, implemented through Smithay.
- Correct behavior on scaled outputs, multiple outputs, hotplug, session locking, and X11 clients through XWayland.
- Performance and frame pacing of existing paths, including layout evaluation, rendering, scan-out, and capture.
- Documentation, source installation, and test coverage for all of the above.

## Out of scope

- **Desktop shell components.** Bars, panels, launchers, notification daemons, wallpaper handling, widgets, menus, and on-screen displays belong to a shell speaking Wayland protocols. Poly's job is to expose what a shell needs, not to become one.
- **A built-in layout collection.** Poly ships one column fallback; every other layout is a JavaScript function. Improving the layout API and the fallback is in scope. Adding a fixed set of Rust layouts, or turning Poly into a layout framework with a preferred paradigm, is not.
- **A plugin system, runtime module loading, or a second scripting language.** Configuration and layouts are JavaScript, and the action vocabulary is the extension surface. A native plugin ABI, dynamic loading, or another configuration language would add a second way to do what already exists.
- **Compatibility aliases and migration readers.** Renamed configuration keys and actions become unknown through normal validation. Alternate vocabulary is allowed only as a deliberate, documented first-class interface, never as a shim for an old name.
- **Reimplementing what Smithay provides**, or forking and patching a dependency to make a local build pass. Upstream fixes belong upstream.
- **Visual effects that bypass the render module.** New visuals land in `src/core/render/`, not as ad-hoc scene hacks in unrelated code.
- **Feature parity with another compositor as the motivation.** "Project X has this" describes Project X, not a problem you have.
- **Per-application special cases** that a window rule, layer rule, or keybinding can already express.
- **Anything already reachable** through configuration, window and layer rules, keybinds, or `poly msg`.
- **Threading the event loop.** The compositor state, renderer, input devices, and QuickJS runtime are not `Send`; that property is load-bearing.
- **Distribution packaging and service management.** The repository ships a source installation and a session entry. It does not maintain distribution packages, systemd units, or a NixOS module.

"Out of scope" is not a verdict on the idea. It means the work does not belong in this project, at this stage, with this maintenance budget.

## How a request is judged

1. **Does it need the compositor?** If a client, a shell, or a script over the IPC socket can do it, that is where it belongs.
2. **Is it mechanism or policy?** Protocols, input, rendering, and window state are mechanism and live in Rust. Placement is policy and belongs in a layout script. A request that blurs the two needs a design discussion first.
3. **Does it extend something that exists, or open a new front?** Sharpening current behavior beats adding surface.
4. **Does it fall out of Smithay and the existing modules?** A feature that needs machinery of its own costs far more than its diff.
5. **Who maintains it in a year?** Every option, key, and code path is carried forward and re-tested on every Smithay bump.

A request that survives all five is worth an issue. One that does not is still worth a conversation, just not a tracking issue.

## Where to raise things

- **Bug or regression:** open an issue in the [repository](https://github.com/Dudly-wayland-project/poly-wm/issues). These are always welcome, including small ones.
- **Idea, question, or "would you consider":** open an issue describing the use case and what you tried. It is faster than a pull request and it survives being wrong.
- **Large or invasive pull request:** agree on the change before writing it. An unsolicited rewrite can be declined on scope alone.

This file is not a promise that the answer stays no forever. Scope widens deliberately, when the foundation is stable enough to carry the addition, and it is recorded here when it does.
