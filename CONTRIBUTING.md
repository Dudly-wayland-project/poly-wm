# Contributing

Poly is a Wayland compositor written in Rust on top of Smithay, with window
layouts written in JavaScript. This file is the contributor-facing entry point:
how to build it, which tests a change needs, and the conventions that keep the
codebase coherent. [AGENTS.md](AGENTS.md) is the full engineering guide and the
reference when this file and the code disagree. Read [SCOPE.md](SCOPE.md) before
proposing a feature; it records what the project takes on and what it declines.

For build prerequisites, native dependencies and backend notes, start with
[docs/building.md](docs/building.md). For installation and the session launcher,
see [docs/installing.md](docs/installing.md).

## Before you start

- Build and run a nested session with `just run` before changing behavior that
  only appears in a live compositor.
- Keep each pull request to one feature, fix or refactor. Drive-by cleanups and
  formatting of untouched code belong in their own change.
- Open an issue before a large or invasive change. An unsolicited rewrite can be
  declined on scope alone.
- Bug reports, including small ones, are always welcome. Include the Poly
  version (`poly --version`), the backend (`udev`, `winit` or `headless`), and
  the relevant log lines.

## Design principles

- **One process, one event loop, one `State`.** The compositor state, Smithay
  renderer, libinput devices and QuickJS runtime are not `Send`. Keep compositor
  work on the main thread inside the calloop event loop. Background threads are
  limited to self-contained helpers that return owned data.
- **Put behavior in the layer that owns the state.** `State` owns the backend,
  `Core` and capture state. `Core` owns the `Space`, protocol globals, layout,
  focus, input, renderer caches, IPC and configuration. Backends present the
  space and translate native events into calls on `Core`; they do not own window
  policy. Do not add a second window list, workspace model, action dispatcher or
  configuration parser.
- **Smithay provides the protocols; Poly provides the policy.** Prefer the
  existing Smithay API over reimplementing protocol machinery, and keep
  backend-independent behavior in `Core`.
- **JavaScript is thread-bound and untrusted.** Configuration and layout scripts
  run on the compositor thread in one QuickJS context. They are bounded by one
  second for a configuration load, ten milliseconds per layout call, 64 MiB of
  memory, a 1 MiB stack and an include depth of 32. Do not remove those limits,
  add blocking host functions, or expose filesystem or process APIs beyond
  `include()`, `read_file()` and the action vocabulary. A timeout must leave the
  compositor responsive and fall back to the previous configuration or the
  built-in column layout.
- **One action vocabulary.** Every action lives in `poly-ipc::Action`. Never add
  a configuration-only action or a CLI-only alias that bypasses the enum.
- **A panic must not take the session down.** `main.rs` installs a panic hook and
  runs under `catch_unwind`, so the `State` is dropped and DRM master, libseat
  and input devices are released. In normal operation, handle malformed client
  input, poisoned locks, missing outputs and failed allocations without
  panicking.
- **Errors belong at the right level.** Library crates use `thiserror`; the
  binary may use `anyhow` at its boundaries. Configuration parsing collects
  errors and warnings. User-visible failures reach the log and, where the user
  may not see a terminal, a Toast.

## Stack

| Layer | Crate or library |
| --- | --- |
| Compositor framework | [Smithay](https://github.com/Smithay/smithay), pinned to a fixed Git revision |
| DRM helpers | `smithay-drm-extras`, from the same Smithay revision |
| Event loop | `calloop` |
| JavaScript | `rquickjs`, linking QuickJS |
| Serialization | `serde`, `serde_json` |
| Command line | `clap` |
| Logging | `tracing`, `tracing-subscriber` |
| D-Bus notifications | `zbus`, optional behind the `dbus` feature |
| Error types | `thiserror` in libraries, `anyhow` at binary boundaries |

Smithay and `smithay-drm-extras` move together. Update both in the workspace
`Cargo.toml`, refresh `Cargo.lock`, and run the full validation suite. Keep
optional integrations behind a Cargo feature, and make sure the featureless
build still compiles and tests. Prefer workspace dependencies and add a crate
only when the standard library or an existing dependency cannot do the job.

## Development commands

The `justfile` wraps the common cases:

| Command | Purpose |
| --- | --- |
| `just build` | Release build. `just features=dbus build` enables D-Bus notifications. |
| `just run` | Nested session inside the current Wayland or X11 desktop. |
| `just validate` | Locate and validate the configuration without starting the compositor. |
| `just check` | `cargo fmt --check`, Clippy with warnings denied, and the workspace test suite. |
| `just install` | Build and install into `/usr/local`, plus the login-screen entry. |
| `just install-user` | The same under `~/.local`, without root. |
| `just session` | Install only the login-screen entry for an existing binary. |
| `just uninstall` / `just uninstall-user` | Remove the installed files; configuration is kept. |

The raw commands are equally valid:

```sh
cargo build --locked
cargo run -- --backend winit
cargo run -- --backend udev
cargo run -- --backend headless
cargo run -- validate
cargo build --features dbus
```

`--backend auto` is the default: it chooses `winit` when a display is
available and `udev` otherwise. A command after `--` runs once the compositor is
up:

```sh
cargo run -- --backend winit -- foot
```

## Testing

### Unit and workspace tests

Add unit tests next to the code they cover, following the existing
`#[cfg(test)]` modules. Parser changes need valid, invalid and boundary-value
cases. Action changes need both `FromStr` and serde/`from_argv` coverage. IPC
changes need JSON round-trip tests and, for event changes, state-diff tests.
Layout changes need a test with a tiny scripted layout where practical.

Run the full gates before finishing:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
```

The featureless build is the baseline. Also check the optional feature when a
change touches it:

```sh
cargo check --workspace --all-targets
cargo check --workspace --all-targets --features dbus
```

### Headless and integration tools

The repository ships focused integration clients under `tools/`:

| Tool | Covers |
| --- | --- |
| `tools/ipc-smoke/smoke.py` | Event-stream replicas against live queries, in a private headless session. |
| `tools/window-smoke/smoke.py` | Kitty-style single-pixel startup buffers, window shaders, rounded corners, fractional scale, and first-configure window-rule sizes, nested in a software-rendered Weston. |
| `tools/capture-bench/` | `ext-image-copy-capture-v1` damage completeness and capture cost. |
| `tools/layout-bench/bench.py` | Layout and move-action cost against a baseline binary. |

Run them from the repository root after a workspace build, for example:

```sh
cargo build --workspace
python3 tools/ipc-smoke/smoke.py
python3 tools/window-smoke/smoke.py
```

For a quick manual headless check, start Poly with a private runtime directory,
find the socket beneath it, and send newline-delimited JSON:

```sh
runtime=$(mktemp -d)
XDG_RUNTIME_DIR="$runtime" target/debug/poly --backend headless &
socket=$(find "$runtime" -name 'poly.*.sock' -print -quit)
printf '"Version"\n' | socat - UNIX-CONNECT:"$socket"
```

`poly msg` needs `POLY_SOCKET`; child processes started by Poly inherit it.

### What needs a real session

Headless tests cannot cover GPU presentation, hardware cursors, libinput device
behavior, or touchpad gestures. A change to rendering, input, scan-out or
hotplug also deserves a run in a real `udev` session. Note in the pull request
what was tested and on which hardware.

## Changing configuration or IPC

For a new configuration field:

1. Add the field and its default to the matching type in
   `poly-config/src/config.rs`.
2. Parse it in `poly-config/src/js/parse.rs`, or add a global helper in
   `poly-config/src/js/builder.rs` when it is registered as a function. Give it
   an unknown-key list and range validation.
3. Wire it into the consumer in `src/core/` rather than leaving a parsed but
   unused field.
4. Update `poly-config/src/default_config.rs` when the annotated default file
   should mention it.
5. Add parser tests, including invalid values.
6. Document it in [docs/config.md](docs/config.md).

For a wire change:

1. Change the serde type in `poly-ipc/src/protocol.rs` or
   `poly-ipc/src/action.rs`.
2. Keep compatibility: add optional or defaulted fields, append variants, and
   never rename existing variants.
3. Update the event diff and state application if needed.
4. Add round-trip tests and, for event changes, state tests.
5. Update [docs/ipc.md](docs/ipc.md) and the relevant `poly msg` command.

For an action, also update `Action::name`, `FromStr`/`from_argv`,
`ARGLESS_ACTIONS`, the parser and round-trip tests, and both
[docs/config.md](docs/config.md) and [docs/ipc.md](docs/ipc.md). The JSON
variant names and the kebab-case spellings are intentionally different; keep
both stable.

## Code style

- Run `cargo fmt --all` before committing. Formatting is not reviewed.
- Clippy runs with warnings denied. Match the surrounding code rather than
  rewriting a file to a different style.
- The project writes an explicit `return` at the end of every function body,
  including closures where it reads naturally. Crates enable
  `#![allow(clippy::needless_return)]` for this reason.
- Follow Rust naming conventions: `snake_case` for functions, modules and
  configuration keys; `PascalCase` for types; `SCREAMING_SNAKE_CASE` for
  constants. Actions and IPC identifiers are kebab-case. Values owned by another
  system keep that system's spelling.
- Public items have doc comments describing behavior, units and ownership.
  Module comments explain why the module exists and any non-obvious invariant.
  Comments explain decisions, not statements; do not narrate history or
  rejected alternatives.
- Keep `unsafe` to the smallest possible block, and give every block a `SAFETY`
  comment naming the invariant and why the surrounding code upholds it. Use the
  safe Smithay or standard-library API first.
- `unwrap`/`expect` are acceptable only where the invariant is truly local and
  provable, or in tests. Prefer `match`, `if let` or an error return, and explain
  an `expect` in its message or a nearby comment.
- Documentation under `docs/` is English-only. Preserve copyright and porting
  headers. When code is ported from niri, smallvil, anvil or another project,
  keep the original notice, record the source repository and file path, and
  update [NOTICE](NOTICE). Do not copy code whose license is incompatible with
  GPL-3.0-or-later.

## Project layout

```text
src/
  main.rs, cli.rs     process entry point, logging, panic hook, CLI
  state.rs            assembles the process and owns State
  core.rs             backend-independent state: Space, globals, layout, input
  backend/            udev, winit and headless presentation and input
  core/handlers/      Wayland protocol handlers, registered with State
  core/layout/        placement, transactions, workspaces, column fallback
  core/render/        window visuals, decorations, blur, shadows, shaders
  core/ipc/           socket server, event diffs and state snapshots
  core/input/         pointer grabs, scroll tracking and input policy
  utils/              portal routing, spawning, signals, region helpers
poly-config/          locate, execute, parse and validate JavaScript config
poly-ipc/             Action, Request/Response/Event, event-state mirror, client
resources/            session launcher, desktop entry and fallback cursor
tools/                smoke tests and benchmarks, not part of the binary
```

The event loop order in `src/state.rs` is deliberate: handle pending output
configuration, refresh capture sessions, clean up popups and locks, update
keyboard focus, send IPC diffs, then render and flush clients. Add periodic work
in the right place rather than adding a second timer with fuzzy ordering.

## Commits and pull requests

Use [Conventional Commits](https://www.conventionalcommits.org/):
`type(scope): imperative summary`, with lowercase types such as `feat`, `fix`,
`perf`, `refactor`, `test`, `docs` or `chore`, and a focused subsystem scope
when it helps (`layout`, `config`, `render`, `ipc`, `capture`).

Default to the summary line alone. Add a body only when it carries information
a reader would otherwise miss: a non-obvious root cause, a constraint that
forced the approach, a behavior change users will notice, or a `Fixes #N`
reference. Do not restate the diff or list touched files.

A pull request should state what changed, why, and what was tested. Update
`docs/config.md` and `docs/ipc.md` in the same change when configuration
fields, defaults, wire types, event ordering or CLI spellings change. Do not
vendor or patch dependencies to make a local build pass.

## Debugging

Logging is controlled by `RUST_LOG`:

```sh
RUST_LOG=poly=debug,smithay=warn poly --backend winit
```

Useful runtime commands:

```sh
poly validate                     # locate and check the configuration
poly socket                       # print the IPC socket path
poly msg version
poly msg outputs
poly msg windows
poly msg event-stream             # one event per line
poly msg metrics                  # frame and capture counters
poly msg xwayland
poly portal status                # where ScreenCast/Screenshot are routed
```

Configuration errors are shown as Toasts and written to the log. A broken
configuration never takes down the running session; the previous configuration
stays active. Rendering errors are logged at `debug` or `warn`, not turned into
panics.

## License

Poly is GPL-3.0-or-later. By contributing, you agree that your changes are
licensed under the same terms. New source files must be compatible with that
license.
