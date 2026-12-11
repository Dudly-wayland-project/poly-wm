//! The JavaScript layout bridge.
//!
//! The configuration loader keeps the QuickJS runtime alive after parsing when
//! the file defines named layouts. The compositor then calls
//! [`LayoutPrograms::arrange`] whenever it needs geometry; a layout error is
//! reported as [`LayoutError`] and the caller falls back to the built-in column
//! layout.
//!
//! Every call runs with its own wall-clock budget and an exception boundary, so
//! a broken layout cannot hang or crash the event loop (`AGENTS.md` §2.7).
//!
//! The runtime and its handles are `!Send` and stay on the thread that loaded
//! the configuration (`AGENTS.md` §2.5). The [`Persistent`] handles in
//! [`LayoutPrograms::programs`] must be dropped before the context they belong
//! to, which is why the field comes first: struct fields drop in declaration
//! order.

use std::cell::Cell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use poly_ipc::{Action, LayoutKind};
use rquickjs::{Array, Context, Ctx, Function, IntoJs, Object, Persistent, Value as JsValue};

use crate::binds::{Key, Keybind};
use crate::config::{Config, LayoutInfo, LayoutOptionValue, OutputConfig};
use crate::error::{Errors, path_index, path_key};
use crate::js::budget::Budget;
use crate::js::builder::LayoutEntry;
use crate::js::ext as ex;
use crate::js::value::Value;

/// How long one layout call (`arrange`, an action, `insert` or `setup`) may
/// run.
const ARRANGE_BUDGET: Duration = Duration::from_millis(10);

/// A rectangle in logical, compositor coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutRect {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width, always positive.
    pub w: i32,
    /// Height, always positive.
    pub h: i32,
}

/// What `arrange(ctx)` returned: geometry for the visible windows, and the ids
/// it asked to hide.
///
/// A hidden window stays in the compositor's layout order and keeps its slot in
/// `ctx.windows` on the next call, but it is not drawn and reserves no geometry.
/// A scrolling layout uses this for the inactive windows stacked in a column:
/// one window shows, the rest are hidden until selected.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArrangeResult {
    /// Visible windows and their output rectangles.
    pub rects: HashMap<u64, LayoutRect>,
    /// Participants that stay in the next context but are not mapped or drawn.
    pub hidden: std::collections::HashSet<u64>,
}

impl ArrangeResult {
    /// Whether the layout placed nothing and hid nothing.
    pub fn is_empty(&self) -> bool {
        return self.rects.is_empty() && self.hidden.is_empty();
    }

    /// The rectangle for a visible window.
    pub fn get(&self, id: &u64) -> Option<&LayoutRect> {
        return self.rects.get(id);
    }

    /// Number of visible windows.
    pub fn len(&self) -> usize {
        return self.rects.len();
    }
}

/// One window passed to `arrange(ctx)`.
#[derive(Debug, Clone)]
pub struct LayoutWindow {
    /// Stable window id, shared with IPC.
    pub id: u64,
    /// `app_id`, when the client set one.
    pub app_id: Option<String>,
    /// Window title.
    pub title: Option<String>,
    /// Whether this is the focused window.
    pub focused: bool,
    /// Current geometry.
    pub rect: LayoutRect,
    /// Client minimum size (`0` means unconstrained).
    pub min_size: (i32, i32),
    /// Client maximum size (`0` means unconstrained).
    pub max_size: (i32, i32),
    /// Whether the compositor currently has this window maximized.
    ///
    /// A layout that declares `handles_maximize` decides how that shows: a
    /// scrolling layout widens the column to the viewport. Other layouts ignore
    /// it, and the compositor stretches the window over the work area instead.
    pub maximized: bool,
}

/// The output part of `ctx.output`.
#[derive(Debug, Clone)]
pub struct LayoutOutput {
    /// Output name (`eDP-1`, `WL-1`, …).
    pub name: String,
    /// Width in logical pixels.
    pub width: i32,
    /// Height in logical pixels.
    pub height: i32,
    /// Fractional scale.
    pub scale: f64,
    /// Work area in logical pixels (output minus exclusive layer zones).
    pub work_area: LayoutRect,
}

/// Identity of the workspace a layout call runs for.
///
/// The id survives reordering the workspace stack (moving a workspace up or
/// down), so a layout can bucket its own state by it. It is only stable for the
/// lifetime of the compositor process, like window ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutWorkspace {
    /// Stable workspace id.
    pub id: u64,
    /// 1-based position in the output's workspace stack.
    pub index: usize,
    /// Whether this workspace currently owns the output's screen.
    ///
    /// `arrange` also runs for workspaces that are not shown (a preview, a
    /// reflow of an inactive workspace). A layout that keeps viewport or
    /// selection state should only write it when this is true.
    pub active: bool,
}

/// Everything a layout sees for one output.
#[derive(Debug, Clone)]
pub struct LayoutContext {
    /// The output being arranged.
    pub output: LayoutOutput,
    /// The workspace being arranged.
    pub workspace: LayoutWorkspace,
    /// Layout participants in logical order, including floating-layout members.
    /// Minimized and compositor-managed fullscreen windows are excluded.
    pub windows: Vec<LayoutWindow>,
    /// Complete participant order, including minimized and fullscreen windows.
    /// Scripts can preserve column membership while a participant is absent
    /// from `windows`; geometry and action orders still use `windows` only.
    pub window_order: Vec<u64>,
    /// Independent floating window ids, bottom to top, excluding minimized and
    /// fullscreen windows. Floating-layout participants remain in `windows`.
    pub floating: Vec<u64>,
    /// Fullscreen window ids.
    pub fullscreen: Vec<u64>,
    /// The focused window id, if any.
    pub focused: Option<u64>,
}

/// State changes requested by a layout action.
///
/// Actions never mutate compositor state directly: they return this object and
/// the layout manager applies the effects in one place. This keeps the Rust
/// window order authoritative while JavaScript owns column grouping and
/// viewport state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LayoutEffects {
    /// Window id that should receive keyboard focus.
    pub focus: Option<u64>,
    /// New participant order, which must be a permutation of the current one.
    pub order: Option<Vec<u64>>,
    /// 1-based workspace to switch to on the action's output.
    pub switch_workspace: Option<usize>,
    /// Ask for another `arrange` call even if nothing else changed.
    pub relayout: bool,
    /// Change the maximized state of the focused window.
    ///
    /// The layout applies it to the compositor state (`window.maximized`), so a
    /// later `arrange` sees the new value and the title-bar button stays in
    /// sync.
    pub maximize: Option<MaximizeEffect>,
}

/// What a layout action asked for the focused window's maximized state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaximizeEffect {
    /// Maximize it.
    Set,
    /// Restore it.
    Clear,
    /// Flip it.
    Toggle,
}

/// A layout failed and the caller should keep the previous geometry or use the
/// built-in fallback.
#[derive(Debug, Clone)]
pub struct LayoutError {
    /// Human-readable error, including the JavaScript stack when available.
    pub message: String,
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return write!(f, "{}", self.message);
    }
}

impl std::error::Error for LayoutError {}

/// One named layout, with its JavaScript handles.
struct Program {
    name: String,
    kind: LayoutKind,
    handles_fullscreen: bool,
    handles_maximize: bool,
    arrange: Persistent<Function<'static>>,
    /// `actions.<name> = ctx => …`.
    actions: HashMap<String, Persistent<Function<'static>>>,
    /// Optional hook deciding where a newly mapped window is inserted.
    insert: Option<Persistent<Function<'static>>>,
    /// The object behind `ctx.state`, private to this layout.
    state: Persistent<Object<'static>>,
}

/// JavaScript layouts that outlive the configuration load.
///
/// Holds the only QuickJS runtime in the compositor. It must stay on the thread
/// that loaded the configuration (`AGENTS.md` §2.5).
pub struct LayoutPrograms {
    /// Handles first: they must be dropped before the context and runtime.
    programs: Vec<Program>,
    context: Context,
    output_options: Vec<(String, OutputConfig)>,
    relayout: Rc<Cell<bool>>,
    gap: i32,
    budget: Arc<Budget>,
}

impl fmt::Debug for LayoutPrograms {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names = self
            .programs
            .iter()
            .map(|program| program.name.as_str())
            .collect::<Vec<_>>();
        return f
            .debug_struct("LayoutPrograms")
            .field("layouts", &names)
            .finish();
    }
}

impl LayoutPrograms {
    /// Validate the `layout()` definitions, fill the matching [`Config`]
    /// fields and keep the functions alive.
    ///
    /// Returns `None` when the configuration defines no layouts. The caller
    /// owns the runtime; it is moved into the returned value only when layouts
    /// exist, so a configuration without them does not keep a QuickJS runtime
    /// alive for the lifetime of the compositor.
    pub(crate) fn build(
        context: Context,
        entries: Vec<LayoutEntry>,
        budget: Arc<Budget>,
        config: &mut Config,
        errors: &mut Errors,
    ) -> Option<Self> {
        let gap = config.general.gap;
        let relayout = Rc::new(Cell::new(false));
        let mut programs = Vec::new();
        let mut metadata = Vec::new();

        context.with(|ctx| {
            for LayoutEntry { name, value } in entries {
                let path = path_key("layouts", &name);
                let value = match value.restore(&ctx) {
                    Ok(value) => value,
                    Err(err) => {
                        errors.error(&path, format!("cannot restore the layout: {err}"));
                        continue;
                    }
                };

                let parsed = parse_program(
                    &ctx,
                    &name,
                    &path,
                    value,
                    LayoutEnv {
                        relayout: &relayout,
                        gap,
                        budget: &budget,
                    },
                    errors,
                );
                let Some((program, info)) = parsed else {
                    continue;
                };
                metadata.push(info);
                programs.push(program);
            }
        });

        // `default_layout` was already parsed from the root object; now that
        // the definitions are known, check that it names one of them.
        if let Some(name) = &config.default_layout {
            let known = name == "columns" || metadata.iter().any(|info| return &info.name == name);
            if !known {
                errors.error(
                    "default_layout",
                    format!("no layout named {name:?} is defined"),
                );
            }
        }
        config.layouts = metadata;
        if programs.is_empty() {
            return None;
        }

        return Some(Self {
            programs,
            context,
            output_options: config.outputs.clone(),
            relayout,
            gap,
            budget,
        });
    }

    /// Names of the configured layouts, in configuration order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        return self
            .programs
            .iter()
            .map(|program| return program.name.as_str());
    }

    /// Whether a layout exists.
    pub fn has(&self, name: &str) -> bool {
        return self
            .programs
            .iter()
            .any(|program| return program.name == name);
    }

    /// Whether a layout defines an action by this name.
    pub fn has_action(&self, name: &str, action: &str) -> bool {
        return self
            .programs
            .iter()
            .find(|program| return program.name == name)
            .is_some_and(|program| return program.actions.contains_key(action));
    }

    /// Interaction and fallback policy; unknown names use native tiling.
    pub fn kind(&self, name: &str) -> LayoutKind {
        return self
            .find(name)
            .map_or(LayoutKind::Tiling, |program| return program.kind);
    }

    /// Whether a layout positions fullscreen windows itself.
    pub fn handles_fullscreen(&self, name: &str) -> bool {
        return self
            .programs
            .iter()
            .find(|program| return program.name == name)
            .is_some_and(|program| return program.handles_fullscreen);
    }

    /// Whether a layout positions maximized windows itself.
    pub fn handles_maximize(&self, name: &str) -> bool {
        return self
            .programs
            .iter()
            .find(|program| return program.name == name)
            .is_some_and(|program| return program.handles_maximize);
    }

    /// Whether a layout called `ctx.relayout()` since the last check.
    pub fn take_relayout(&self) -> bool {
        let requested = self.relayout.get();
        self.relayout.set(false);
        return requested;
    }

    /// Call `arrange(ctx)` for one output.
    pub fn arrange(
        &self,
        name: &str,
        context: &LayoutContext,
    ) -> Result<ArrangeResult, LayoutError> {
        let Some(program) = self.find(name) else {
            return Err(no_layout(name));
        };
        let options = self.options_for(&context.output.name);

        return self.context.with(|ctx| {
            return with_budget(&self.budget, &ctx, || {
                let context_object =
                    self.build_context(&ctx, program, context, options.as_ref())?;
                let arrange = program.arrange.clone().restore(&ctx).map_err(|err| {
                    return LayoutError {
                        message: format!("cannot restore layout {name:?}: {err}"),
                    };
                })?;
                let value = arrange
                    .call::<_, JsValue>((context_object,))
                    .map_err(|err| {
                        return LayoutError {
                            message: super::format_error(&ctx, &err),
                        };
                    })?;
                return parse_result(&ctx, value);
            });
        });
    }

    /// Call an action declared by a layout.
    ///
    /// The handler receives the same context object `arrange` gets, plus an
    /// array of the string arguments from the keybinding or IPC request. It
    /// must return an object of effects (or nothing).
    pub fn invoke_action(
        &self,
        layout: &str,
        action: &str,
        context: &LayoutContext,
        args: &[String],
    ) -> Result<LayoutEffects, LayoutError> {
        let Some(program) = self.find(layout) else {
            return Err(no_layout(layout));
        };
        let Some(function) = program.actions.get(action) else {
            let mut names = program.actions.keys().cloned().collect::<Vec<_>>();
            names.sort();
            let defined = if names.is_empty() {
                "it defines no actions".to_owned()
            } else {
                format!("defined actions: {}", names.join(", "))
            };
            return Err(LayoutError {
                message: format!("layout {layout:?} has no action named {action:?} ({defined})"),
            });
        };
        let options = self.options_for(&context.output.name);

        return self.context.with(|ctx| {
            return with_budget(&self.budget, &ctx, || {
                let context_object =
                    self.build_context(&ctx, program, context, options.as_ref())?;
                let args_array =
                    Array::new(ctx.clone()).map_err(|err| return context_error(&ctx, &err))?;
                for (index, arg) in args.iter().enumerate() {
                    args_array
                        .set(index, arg.as_str())
                        .map_err(|err| return context_error(&ctx, &err))?;
                }
                let function = function.clone().restore(&ctx).map_err(|err| {
                    return LayoutError {
                        message: format!("cannot restore action {action:?}: {err}"),
                    };
                })?;
                let value = function
                    .call::<_, JsValue>((context_object, args_array))
                    .map_err(|err| {
                        return LayoutError {
                            message: super::format_error(&ctx, &err),
                        };
                    })?;
                return parse_effects(&ctx, value);
            });
        });
    }

    /// Ask the layout where a newly mapped window should go.
    ///
    /// Returns a 0-based insertion index, or `None` when the layout has no
    /// `insert` hook or returns nothing.
    pub fn insert(
        &self,
        layout: &str,
        context: &LayoutContext,
        window: &LayoutWindow,
    ) -> Result<Option<usize>, LayoutError> {
        let Some(program) = self.find(layout) else {
            return Err(no_layout(layout));
        };
        let Some(function) = &program.insert else {
            return Ok(None);
        };
        let options = self.options_for(&context.output.name);

        return self.context.with(|ctx| {
            return with_budget(&self.budget, &ctx, || {
                let context_object =
                    self.build_context(&ctx, program, context, options.as_ref())?;
                let window_object = build_window(&ctx, window)?;
                let function = function.clone().restore(&ctx).map_err(|err| {
                    return LayoutError {
                        message: format!("cannot restore the insert hook of {layout:?}: {err}"),
                    };
                })?;
                let value = function
                    .call::<_, JsValue>((context_object, window_object))
                    .map_err(|err| {
                        return LayoutError {
                            message: super::format_error(&ctx, &err),
                        };
                    })?;
                if value.is_null() || value.is_undefined() {
                    return Ok(None);
                }
                let kind = value.type_name();
                return match value.as_number() {
                    Some(index) if index.fract() == 0.0 && index >= 1.0 => {
                        Ok(Some(index as usize - 1))
                    }
                    _ => Err(LayoutError {
                        message: format!("insert() must return a position from 1, got {kind}"),
                    }),
                };
            });
        });
    }

    fn find(&self, name: &str) -> Option<&Program> {
        return self
            .programs
            .iter()
            .find(|program| return program.name == name);
    }

    /// Build the `ctx` object one layout call receives.
    fn build_context<'js>(
        &self,
        ctx: &Ctx<'js>,
        program: &Program,
        context: &LayoutContext,
        options: Option<&OutputConfig>,
    ) -> Result<Object<'js>, LayoutError> {
        let table = new_object(ctx)?;

        let output = new_object(ctx)?;
        set(ctx, &output, "name", context.output.name.as_str())?;
        set(ctx, &output, "width", context.output.width)?;
        set(ctx, &output, "height", context.output.height)?;
        set(ctx, &output, "scale", context.output.scale)?;
        set(
            ctx,
            &output,
            "work_area",
            rect_object(ctx, &context.output.work_area)?,
        )?;
        set(ctx, &table, "output", output)?;

        let workspace = new_object(ctx)?;
        set(ctx, &workspace, "id", context.workspace.id)?;
        set(ctx, &workspace, "index", context.workspace.index)?;
        set(ctx, &workspace, "active", context.workspace.active)?;
        set(ctx, &table, "workspace", workspace)?;

        let windows = new_array(ctx)?;
        for (index, window) in context.windows.iter().enumerate() {
            windows
                .set(index, build_window(ctx, window)?)
                .map_err(|err| return context_error(ctx, &err))?;
        }
        set(ctx, &table, "windows", windows)?;

        let order = new_array(ctx)?;
        for (index, id) in context.window_order.iter().enumerate() {
            order
                .set(index, *id)
                .map_err(|err| return context_error(ctx, &err))?;
        }
        set(ctx, &table, "window_order", order)?;

        let floating = new_array(ctx)?;
        for (index, id) in context.floating.iter().enumerate() {
            floating
                .set(index, *id)
                .map_err(|err| return context_error(ctx, &err))?;
        }
        set(ctx, &table, "floating", floating)?;

        let fullscreen = new_array(ctx)?;
        for (index, id) in context.fullscreen.iter().enumerate() {
            fullscreen
                .set(index, *id)
                .map_err(|err| return context_error(ctx, &err))?;
        }
        set(ctx, &table, "fullscreen", fullscreen)?;

        if let Some(id) = context.focused {
            set(ctx, &table, "focused", id)?;
        }

        let options_object = new_object(ctx)?;
        if let Some(options) = options {
            for (key, value) in &options.layout_options {
                match value {
                    LayoutOptionValue::Bool(value) => set(ctx, &options_object, key, *value)?,
                    LayoutOptionValue::Integer(value) => set(ctx, &options_object, key, *value)?,
                    LayoutOptionValue::Number(value) => set(ctx, &options_object, key, *value)?,
                    LayoutOptionValue::String(value) => {
                        set(ctx, &options_object, key, value.as_str())?
                    }
                }
            }
        }
        set(ctx, &table, "options", options_object)?;

        set(ctx, &table, "gap", self.gap)?;

        let state = program.state.clone().restore(ctx).map_err(|err| {
            return LayoutError {
                message: format!("cannot restore the layout state: {err}"),
            };
        })?;
        set(ctx, &table, "state", state)?;
        set(ctx, &table, "relayout", self.relayout_function(ctx)?)?;

        return Ok(table);
    }

    /// The `ctx.relayout()` helper, bound to this layout set's flag.
    fn relayout_function<'js>(&self, ctx: &Ctx<'js>) -> Result<Function<'js>, LayoutError> {
        let relayout = self.relayout.clone();
        return Function::new(ctx.clone(), move || return relayout.set(true))
            .map_err(|err| return context_error(ctx, &err));
    }

    /// The `layout_options` of the most specific matching `outputs` entry,
    /// merged with the defaults a glob entry provides.
    fn options_for(&self, output: &str) -> Option<OutputConfig> {
        return crate::config::resolved_output(&self.output_options, output);
    }
}

/// Cover context construction, the call, result accessors and error formatting
/// with one deadline. Even a successful result must not hide an interrupt.
fn with_budget<T>(
    budget: &Budget,
    ctx: &Ctx<'_>,
    call: impl FnOnce() -> Result<T, LayoutError>,
) -> Result<T, LayoutError> {
    let _guard = budget.enter(ARRANGE_BUDGET);
    let result = call();
    if budget.expired() {
        // Discard any interrupt exception without inspecting script-controlled
        // fields, so the next call starts with a clean exception state.
        ctx.catch();
        return Err(LayoutError {
            message: "the layout ran too long (infinite loop?)".to_owned(),
        });
    }
    return result;
}

/// The layout-wide environment shared by every `layout()` definition in one
/// configuration.
///
/// Bundled so the per-definition parser and the helpers it calls only carry
/// what is specific to that definition.
#[derive(Clone, Copy)]
struct LayoutEnv<'a> {
    /// Set by `ctx.relayout()`, consumed by [`LayoutPrograms::take_relayout`].
    relayout: &'a Rc<Cell<bool>>,
    /// `general.gap`, exposed as `ctx.gap`.
    gap: i32,
    /// Armed around every call into JavaScript.
    budget: &'a Budget,
}

/// Parse one `layout(name, …)` definition.
fn parse_program<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    path: &str,
    value: JsValue<'js>,
    env: LayoutEnv<'_>,
    errors: &mut Errors,
) -> Option<(Program, LayoutInfo)> {
    let LayoutEnv {
        relayout,
        gap,
        budget,
    } = env;
    let mut setup = None;
    let mut kind = LayoutKind::Tiling;
    let mut handles_fullscreen = false;
    let mut handles_maximize = false;
    let mut actions = HashMap::new();
    let mut keybinds = Vec::new();
    let mut insert = None;

    let arrange = if let Some(function) = value.as_function() {
        function.clone()
    } else if let Some(object) = value.as_object() {
        warn_unknown_object(
            object,
            path,
            &[
                "arrange",
                "kind",
                "setup",
                "handles_fullscreen",
                "handles_maximize",
                "actions",
                "keybinds",
                "insert",
            ],
            errors,
        );

        if let Some(value) = get_field(ctx, object, "kind", path, errors) {
            if !value.is_undefined() {
                kind = match value
                    .as_string()
                    .and_then(|value| return value.to_string().ok())
                    .as_deref()
                {
                    Some("tiling") => LayoutKind::Tiling,
                    Some("floating") => LayoutKind::Floating,
                    _ => {
                        errors.error(
                            path_key(path, "kind"),
                            "expected \"tiling\" or \"floating\"",
                        );
                        return None;
                    }
                };
            }
        }
        let arrange = match function_field(ctx, object, "arrange", path, errors) {
            Ok(Some(function)) => function,
            Ok(None) => {
                errors.error(path, "a layout definition needs an `arrange` function");
                return None;
            }
            Err(()) => return None,
        };
        setup = function_field(ctx, object, "setup", path, errors)
            .ok()
            .flatten();
        insert = function_field(ctx, object, "insert", path, errors)
            .ok()
            .flatten();
        handles_fullscreen = boolean_field(ctx, object, "handles_fullscreen", path, errors)
            .ok()
            .flatten()
            .unwrap_or_default();
        handles_maximize = boolean_field(ctx, object, "handles_maximize", path, errors)
            .ok()
            .flatten()
            .unwrap_or_default();
        actions = parse_actions(ctx, object, path, errors);
        keybinds = parse_layout_keybinds(ctx, object, path, &actions, errors);
        arrange
    } else {
        errors.error(
            path,
            format!(
                "expected a function or a layout definition object, got {}",
                value.type_name()
            ),
        );
        return None;
    };

    let state = match Object::new(ctx.clone()) {
        Ok(state) => state,
        Err(err) => {
            errors.error(path, format!("cannot create the layout state: {err}"));
            return None;
        }
    };

    if let Some(setup) = setup {
        let result = with_budget(budget, ctx, || {
            let handle = build_handle(ctx, gap, relayout, &state)?;
            setup.call::<_, ()>((handle,)).map_err(|err| {
                return LayoutError {
                    message: super::format_error(ctx, &err),
                };
            })?;
            return Ok(());
        });
        if let Err(err) = result {
            errors.error(path, format!("layout setup failed: {err}"));
        }
    }

    let info = LayoutInfo {
        name: name.to_owned(),
        kind,
        handles_fullscreen,
        handles_maximize,
        keybinds,
    };
    let program = Program {
        name: name.to_owned(),
        kind,
        handles_fullscreen,
        handles_maximize,
        arrange: Persistent::save(ctx, arrange),
        actions: actions
            .into_iter()
            .map(|(name, function)| return (name, Persistent::save(ctx, function)))
            .collect(),
        insert: insert.map(|function| return Persistent::save(ctx, function)),
        state: Persistent::save(ctx, state),
    };
    return Some((program, info));
}

/// The object `setup()` receives: the parts of `ctx` that exist before there
/// are any windows.
fn build_handle<'js>(
    ctx: &Ctx<'js>,
    gap: i32,
    relayout: &Rc<Cell<bool>>,
    state: &Object<'js>,
) -> Result<Object<'js>, LayoutError> {
    let handle = new_object(ctx)?;
    set(ctx, &handle, "gap", gap)?;
    set(ctx, &handle, "state", state.clone())?;
    let flag = relayout.clone();
    let function = Function::new(ctx.clone(), move || return flag.set(true))
        .map_err(|err| return context_error(ctx, &err))?;
    set(ctx, &handle, "relayout", function)?;
    return Ok(handle);
}

fn parse_actions<'js>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    path: &str,
    errors: &mut Errors,
) -> HashMap<String, Function<'js>> {
    let mut actions = HashMap::new();
    let Some(value) = get_field(ctx, object, "actions", path, errors) else {
        return actions;
    };
    if value.is_undefined() || value.is_null() {
        return actions;
    }
    let Some(entries) = value.as_object() else {
        errors.error(
            path_key(path, "actions"),
            format!("expected an object, got {}", value.type_name()),
        );
        return actions;
    };
    let actions_path = path_key(path, "actions");
    for entry in entries.props::<String, JsValue>() {
        let (name, value) = match entry {
            Ok(pair) => pair,
            Err(err) => {
                errors.error(
                    &actions_path,
                    format!(
                        "cannot read the actions: {}",
                        super::format_error(ctx, &err)
                    ),
                );
                return actions;
            }
        };
        let entry_path = path_key(&actions_path, &name);
        if name.is_empty() {
            errors.error(entry_path, "action names must not be empty");
            continue;
        }
        let kind = value.type_name();
        match value.into_function() {
            Some(function) => {
                actions.insert(name, function);
            }
            None => errors.error(entry_path, format!("expected a function, got {kind}")),
        }
    }
    return actions;
}

fn parse_layout_keybinds<'js>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    path: &str,
    actions: &HashMap<String, Function<'js>>,
    errors: &mut Errors,
) -> Vec<Keybind> {
    let mut keybinds = Vec::new();
    let Some(value) = get_field(ctx, object, "keybinds", path, errors) else {
        return keybinds;
    };
    if value.is_undefined() || value.is_null() {
        return keybinds;
    }
    let table = match super::builder::convert(ctx, &value) {
        Ok(Value::Table(table)) => table,
        Ok(other) => {
            errors.error(
                path_key(path, "keybinds"),
                format!("expected an object, got {}", other.type_name()),
            );
            return keybinds;
        }
        Err(err) => {
            errors.error(
                path_key(path, "keybinds"),
                format!(
                    "cannot read the keybindings: {}",
                    super::format_error(ctx, &err)
                ),
            );
            return keybinds;
        }
    };

    let keybinds_path = path_key(path, "keybinds");
    for (name, value) in ex::string_entries(&table, &keybinds_path, errors) {
        let bind_path = path_key(&keybinds_path, &name);
        let key = match name.parse::<Key>() {
            Ok(key) => key,
            Err(err) => {
                errors.error(&bind_path, err.to_string());
                continue;
            }
        };
        let Some((action, repeat)) = parse_layout_bind(&value, &bind_path, actions, errors) else {
            continue;
        };
        keybinds.push(Keybind {
            key,
            action,
            repeat,
        });
    }
    return keybinds;
}

/// A layout keybinding value: an action name, `["name", …args]`, or
/// `{ action: "name", args: [ … ] }`.
fn parse_layout_bind<'js>(
    value: &Value,
    path: &str,
    actions: &HashMap<String, Function<'js>>,
    errors: &mut Errors,
) -> Option<(Action, bool)> {
    let (name, args, repeat) = match value {
        Value::String(_) => {
            let name = action_name(value, path, errors)?;
            (name, Vec::new(), true)
        }
        Value::Table(table) => {
            if let Some(action) = ex::field(table, "action") {
                ex::warn_unknown(
                    table,
                    path,
                    &["action", "args", "key_repeat", "repeat"],
                    errors,
                );
                let name = action_name(&action, &path_key(path, "action"), errors)?;
                let args = ex::string_list(table, "args", path, errors).unwrap_or_default();
                let repeat = ex::boolean(table, "key_repeat", path, errors)
                    .or_else(|| return ex::boolean(table, "repeat", path, errors))
                    .unwrap_or(true);
                (name, args, repeat)
            } else {
                let mut values = Vec::new();
                for (index, item) in table.sequence_values().iter().enumerate() {
                    let item_path = path_index(path, index + 1);
                    let Value::String(text) = item else {
                        errors.error(
                            item_path,
                            format!("expected an action name string, got {}", item.type_name()),
                        );
                        return None;
                    };
                    values.push(text.as_str().to_owned());
                }
                let Some(name) = values.first().cloned() else {
                    errors.error(
                        path,
                        "expected an action, e.g. \"focus-left\" or [\"focus-left\", \"arg\"]",
                    );
                    return None;
                };
                let args = values.into_iter().skip(1).collect();
                (name, args, true)
            }
        }
        other => {
            errors.error(
                path,
                format!("expected an action name or list, got {}", other.type_name()),
            );
            return None;
        }
    };

    if !actions.contains_key(&name) {
        let mut defined = actions.keys().cloned().collect::<Vec<_>>();
        defined.sort();
        let message = if defined.is_empty() {
            format!("the layout defines no action named {name:?}")
        } else {
            format!(
                "the layout defines no action named {name:?} (defined: {})",
                defined.join(", ")
            )
        };
        errors.error(path, message);
        return None;
    }
    return Some((Action::LayoutAction { name, args }, repeat));
}

fn action_name(value: &Value, path: &str, errors: &mut Errors) -> Option<String> {
    return match value {
        Value::String(name) if !name.as_str().is_empty() => Some(name.as_str().to_owned()),
        Value::String(_) => {
            errors.error(path, "action names must not be empty");
            None
        }
        other => {
            errors.error(
                path,
                format!("expected an action name, got {}", other.type_name()),
            );
            None
        }
    };
}

/// The `arrange()` result: an object keyed by window id.
///
/// JavaScript object keys are strings, so the id is parsed from the key. An
/// array is rejected explicitly: its keys are `0..n`, which would silently
/// look like window ids.
fn parse_result<'js>(ctx: &Ctx<'js>, value: JsValue<'js>) -> Result<ArrangeResult, LayoutError> {
    if value.is_undefined() || value.is_null() {
        return Err(LayoutError {
            message: format!(
                "arrange() must return an object of geometries, got {}",
                value.type_name()
            ),
        });
    }
    if value.is_array() {
        return Err(LayoutError {
            message: "arrange() must return an object keyed by window id, not an array".to_owned(),
        });
    }
    let Some(object) = value.as_object() else {
        return Err(LayoutError {
            message: format!(
                "arrange() must return an object of geometries, got {}",
                value.type_name()
            ),
        });
    };

    let mut result = ArrangeResult::default();
    for entry in object.props::<String, JsValue>() {
        let (key, value) = match entry {
            Ok(pair) => pair,
            Err(err) => {
                return Err(LayoutError {
                    message: format!(
                        "cannot read the arrange() result: {}",
                        super::format_error(ctx, &err)
                    ),
                });
            }
        };
        let id = match key.parse::<u64>() {
            Ok(id) => id,
            Err(_) => {
                return Err(LayoutError {
                    message: format!("arrange() returned a non-window key {key:?}"),
                });
            }
        };
        // `null` and `{ hidden: true }` both mean "do not show this window".
        // A window stacked behind another in the same column uses it.
        if value.is_null() || value.is_undefined() {
            result.hidden.insert(id);
            continue;
        }
        let Some(rect) = value.as_object() else {
            return Err(LayoutError {
                message: format!(
                    "arrange() geometry for window {id} is {}, expected an object",
                    value.type_name()
                ),
            });
        };
        let hidden = rect.get::<_, JsValue>("hidden").map_err(|err| {
            return LayoutError {
                message: format!(
                    "cannot read window {id} field hidden: {}",
                    super::format_error(ctx, &err)
                ),
            };
        })?;
        if !hidden.is_undefined() && hidden.as_bool().is_none() {
            return Err(LayoutError {
                message: format!("window {id} field hidden must be a boolean"),
            });
        }
        if hidden.as_bool() == Some(true) {
            result.hidden.insert(id);
            continue;
        }
        let x = number_field(ctx, rect, "x", id)?;
        let y = number_field(ctx, rect, "y", id)?;
        let w = number_field(ctx, rect, "w", id)?;
        let h = number_field(ctx, rect, "h", id)?;
        if w <= 0 || h <= 0 {
            return Err(LayoutError {
                message: format!("arrange() geometry for window {id} has a non-positive size"),
            });
        }
        result.rects.insert(id, LayoutRect { x, y, w, h });
    }
    return Ok(result);
}

/// Parse the object a layout action returned.
///
/// Unknown fields are ignored so a layout can carry its own bookkeeping in the
/// same object. Supported fields are `focus`, `order`, `switch_workspace` and
/// `relayout`.
fn parse_effects<'js>(ctx: &Ctx<'js>, value: JsValue<'js>) -> Result<LayoutEffects, LayoutError> {
    let mut effects = LayoutEffects::default();
    if value.is_undefined() || value.is_null() {
        return Ok(effects);
    }
    let Some(object) = value.as_object() else {
        return Err(LayoutError {
            message: format!(
                "an action must return an object of effects or nothing, got {}",
                value.type_name()
            ),
        });
    };

    let focus = effect_field(ctx, object, "focus")?;
    if !focus.is_undefined() && !focus.is_null() {
        let kind = focus.type_name();
        let Some(id) = focus.as_number() else {
            return Err(LayoutError {
                message: format!("effect `focus` must be a window id, got {kind}"),
            });
        };
        if id.fract() != 0.0 || id < 1.0 {
            return Err(LayoutError {
                message: format!("effect `focus` must be a window id, got {kind}"),
            });
        }
        effects.focus = Some(id as u64);
    }

    let order = effect_field(ctx, object, "order")?;
    if !order.is_undefined() && !order.is_null() {
        let kind = order.type_name();
        let Some(array) = order.into_array() else {
            return Err(LayoutError {
                message: format!("effect `order` must be a list of window ids, got {kind}"),
            });
        };
        let mut ids = Vec::with_capacity(array.len());
        for index in 0..array.len() {
            let item = array.get::<JsValue>(index).map_err(|err| {
                return LayoutError {
                    message: format!(
                        "cannot read the action effects: {}",
                        super::format_error(ctx, &err)
                    ),
                };
            })?;
            let kind = item.type_name();
            match item.as_number() {
                Some(id) if id.fract() == 0.0 && id >= 1.0 => ids.push(id as u64),
                _ => {
                    return Err(LayoutError {
                        message: format!("effect `order` must contain window ids, got {kind}"),
                    });
                }
            }
        }
        effects.order = Some(ids);
    }

    let workspace = effect_field(ctx, object, "switch_workspace")?;
    if !workspace.is_undefined() && !workspace.is_null() {
        let kind = workspace.type_name();
        let Some(index) = workspace.as_number() else {
            return Err(LayoutError {
                message: format!(
                    "effect `switch_workspace` must be a 1-based workspace number, got {kind}"
                ),
            });
        };
        if index.fract() != 0.0 || index < 1.0 {
            return Err(LayoutError {
                message: format!(
                    "effect `switch_workspace` must be a 1-based workspace number, got {kind}"
                ),
            });
        }
        effects.switch_workspace = Some(index as usize);
    }

    let relayout = effect_field(ctx, object, "relayout")?;
    if !relayout.is_undefined() && !relayout.is_null() {
        let kind = relayout.type_name();
        let Some(value) = relayout.as_bool() else {
            return Err(LayoutError {
                message: format!("effect `relayout` must be a boolean, got {kind}"),
            });
        };
        effects.relayout = value;
    }

    let maximize = effect_field(ctx, object, "maximize")?;
    if !maximize.is_undefined() && !maximize.is_null() {
        let kind = maximize.type_name();
        if let Some(value) = maximize.as_bool() {
            effects.maximize = Some(if value {
                MaximizeEffect::Set
            } else {
                MaximizeEffect::Clear
            });
        } else if maximize
            .as_string()
            .and_then(|value| return value.to_string().ok())
            .as_deref()
            == Some("toggle")
        {
            effects.maximize = Some(MaximizeEffect::Toggle);
        } else {
            return Err(LayoutError {
                message: format!("effect `maximize` must be true, false or \"toggle\", got {kind}"),
            });
        }
    }

    return Ok(effects);
}

fn effect_field<'js>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    key: &str,
) -> Result<JsValue<'js>, LayoutError> {
    return object.get::<_, JsValue>(key).map_err(|err| {
        return LayoutError {
            message: format!(
                "cannot read the action effects: {}",
                super::format_error(ctx, &err)
            ),
        };
    });
}

fn number_field<'js>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    key: &str,
    id: u64,
) -> Result<i32, LayoutError> {
    let value = object.get::<_, JsValue>(key).map_err(|err| {
        return LayoutError {
            message: format!(
                "cannot read window {id} field {key}: {}",
                super::format_error(ctx, &err)
            ),
        };
    })?;
    let kind = value.type_name();
    let Some(number) = value.as_number() else {
        return Err(LayoutError {
            message: format!("window {id} field {key} is a {kind}, expected a number"),
        });
    };
    if !number.is_finite() || number < f64::from(i32::MIN) || number > f64::from(i32::MAX) {
        return Err(LayoutError {
            message: format!("window {id} field {key} is out of range"),
        });
    }
    return Ok(number.round() as i32);
}

/// The object describing one window to a layout.
fn build_window<'js>(ctx: &Ctx<'js>, window: &LayoutWindow) -> Result<Object<'js>, LayoutError> {
    let entry = new_object(ctx)?;
    set(ctx, &entry, "id", window.id)?;
    if let Some(app_id) = &window.app_id {
        set(ctx, &entry, "app_id", app_id.as_str())?;
    }
    if let Some(title) = &window.title {
        set(ctx, &entry, "title", title.as_str())?;
    }
    set(ctx, &entry, "focused", window.focused)?;
    set(ctx, &entry, "maximized", window.maximized)?;
    set(ctx, &entry, "x", window.rect.x)?;
    set(ctx, &entry, "y", window.rect.y)?;
    set(ctx, &entry, "w", window.rect.w)?;
    set(ctx, &entry, "h", window.rect.h)?;
    set(ctx, &entry, "geometry", rect_object(ctx, &window.rect)?)?;
    let min_size = new_object(ctx)?;
    set(ctx, &min_size, "w", window.min_size.0)?;
    set(ctx, &min_size, "h", window.min_size.1)?;
    set(ctx, &entry, "min_size", min_size)?;
    let max_size = new_object(ctx)?;
    set(ctx, &max_size, "w", window.max_size.0)?;
    set(ctx, &max_size, "h", window.max_size.1)?;
    set(ctx, &entry, "max_size", max_size)?;
    return Ok(entry);
}

fn rect_object<'js>(ctx: &Ctx<'js>, rect: &LayoutRect) -> Result<Object<'js>, LayoutError> {
    let object = new_object(ctx)?;
    set(ctx, &object, "x", rect.x)?;
    set(ctx, &object, "y", rect.y)?;
    set(ctx, &object, "w", rect.w)?;
    set(ctx, &object, "h", rect.h)?;
    return Ok(object);
}

fn new_object<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>, LayoutError> {
    return Object::new(ctx.clone()).map_err(|err| return context_error(ctx, &err));
}

fn new_array<'js>(ctx: &Ctx<'js>) -> Result<Array<'js>, LayoutError> {
    return Array::new(ctx.clone()).map_err(|err| return context_error(ctx, &err));
}

fn set<'js>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    key: &str,
    value: impl IntoJs<'js>,
) -> Result<(), LayoutError> {
    return object
        .set(key, value)
        .map_err(|err| return context_error(ctx, &err));
}

fn context_error(ctx: &Ctx<'_>, err: &rquickjs::Error) -> LayoutError {
    return LayoutError {
        message: format!(
            "cannot build the layout context: {}",
            super::format_error(ctx, err)
        ),
    };
}

fn no_layout(name: &str) -> LayoutError {
    return LayoutError {
        message: format!("no layout named {name:?}"),
    };
}

/// A field that holds a JavaScript function.
///
/// `Ok(None)` means the field is absent; `Err(())` means it was present but not
/// a function, and the problem is already recorded.
fn function_field<'js>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    key: &str,
    path: &str,
    errors: &mut Errors,
) -> Result<Option<Function<'js>>, ()> {
    let Some(value) = get_field(ctx, object, key, path, errors) else {
        return Err(());
    };
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    let kind = value.type_name();
    return match value.into_function() {
        Some(function) => Ok(Some(function)),
        None => {
            errors.error(
                path_key(path, key),
                format!("expected a function, got {kind}"),
            );
            Err(())
        }
    };
}

/// A boolean-valued field.
fn boolean_field<'js>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    key: &str,
    path: &str,
    errors: &mut Errors,
) -> Result<Option<bool>, ()> {
    let Some(value) = get_field(ctx, object, key, path, errors) else {
        return Err(());
    };
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    let kind = value.type_name();
    return match value.as_bool() {
        Some(value) => Ok(Some(value)),
        None => {
            errors.error(
                path_key(path, key),
                format!("expected a boolean, got {kind}"),
            );
            Err(())
        }
    };
}

/// Read one field, reporting a JavaScript exception as a configuration error.
fn get_field<'js>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    key: &str,
    path: &str,
    errors: &mut Errors,
) -> Option<JsValue<'js>> {
    return match object.get::<_, JsValue>(key) {
        Ok(value) => Some(value),
        Err(err) => {
            errors.error(
                path_key(path, key),
                format!("cannot read the value: {}", super::format_error(ctx, &err)),
            );
            None
        }
    };
}

fn warn_unknown_object(object: &Object<'_>, path: &str, known: &[&str], errors: &mut Errors) {
    for key in object.keys::<String>() {
        let Ok(key) = key else {
            continue;
        };
        if !known.contains(&key.as_str()) {
            errors.warn(path_key(path, &key), "unknown setting, it will be ignored");
        }
    }
}

#[cfg(test)]
mod budget_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConfigLoadResult;
    use crate::js::test_support::{expect_config, layout_context, layout_entry};

    #[test]
    fn layout_kinds_default_to_tiling_and_preserve_hooks() {
        let (config, loaded) = expect_config(
            "layout-kinds",
            r#"
            layout("plain", ctx => ({}));
            layout("explicit", { kind: "tiling", arrange: ctx => ({}) });
            layout("free", {
                kind: "floating", setup: ctx => { ctx.state.ready = true; },
                arrange: ctx => { if (!ctx.state.ready) throw Error("setup"); return {}; },
                insert: (ctx, window) => 1,
                actions: { refresh: ctx => ({ relayout: true }) },
                keybinds: { "Mod+R": "refresh" },
            });
            default_layout("free");
        "#,
        );
        assert_eq!(
            config
                .layouts
                .iter()
                .map(|info| return info.kind)
                .collect::<Vec<_>>(),
            [LayoutKind::Tiling, LayoutKind::Tiling, LayoutKind::Floating]
        );
        let programs = programs(&loaded);
        assert_eq!(programs.kind("free"), LayoutKind::Floating);
        assert_eq!(programs.kind("columns"), LayoutKind::Tiling);
        assert_eq!(programs.kind("missing"), LayoutKind::Tiling);
        assert!(
            programs
                .arrange("free", &layout_context())
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            programs
                .insert("free", &layout_context(), &layout_entry())
                .unwrap(),
            Some(0)
        );
        assert!(
            programs
                .invoke_action("free", "refresh", &layout_context(), &[])
                .unwrap()
                .relayout
        );
        assert!(loaded.warnings.is_empty());
    }

    #[test]
    fn invalid_layout_kinds_are_errors_and_arrange_remains_required() {
        use crate::js::test_support::{error_text, expect_errors};
        for (index, value) in [
            "null",
            "true",
            "42",
            "{}",
            "[]",
            "\"Floating\"",
            "\"unknown\"",
        ]
        .iter()
        .enumerate()
        {
            let errors = expect_errors(
                &format!("invalid-layout-kind-{index}"),
                &format!("layout('bad', {{ kind: {value}, arrange: ctx => ({{}}) }});"),
            );
            assert!(error_text(&errors).contains("kind"));
        }
        let errors = expect_errors(
            "floating-missing-arrange",
            "layout('bad', {kind: 'floating'});",
        );
        assert!(error_text(&errors).contains("arrange"));
    }

    /// A context with two tiled windows, ids 3 and 4.
    fn two_windows() -> LayoutContext {
        let mut context = layout_context();
        context.windows = vec![
            LayoutWindow {
                id: 3,
                app_id: Some("foot".into()),
                title: Some("shell".into()),
                focused: true,
                rect: LayoutRect {
                    x: 10,
                    y: 20,
                    w: 100,
                    h: 200,
                },
                min_size: (0, 0),
                max_size: (0, 0),
                maximized: false,
            },
            LayoutWindow {
                id: 4,
                app_id: None,
                title: None,
                focused: false,
                rect: LayoutRect {
                    x: 0,
                    y: 0,
                    w: 300,
                    h: 400,
                },
                min_size: (0, 0),
                max_size: (0, 0),
                maximized: false,
            },
        ];
        context.focused = Some(3);
        return context;
    }

    fn programs(result: &ConfigLoadResult) -> &LayoutPrograms {
        return result
            .layout_programs
            .as_ref()
            .expect("the layout programs should stay alive");
    }

    #[test]
    fn arrange_returns_geometry_keyed_by_window_id() {
        let (config, result) = expect_config(
            "arrange",
            r#"
            config({ general: { gap: 5 } });
            layout("columns", ctx => {
                const out = {};
                let x = ctx.output.work_area.x;
                for (const window of ctx.windows) {
                    out[window.id] = { x: x, y: ctx.output.work_area.y, w: window.w, h: window.h };
                    x += window.w + ctx.gap;
                }
                return out;
            });
            "#,
        );
        assert_eq!(config.general.gap, 5);

        let arranged = programs(&result)
            .arrange("columns", &two_windows())
            .unwrap();
        assert_eq!(arranged.len(), 2);
        assert_eq!(
            arranged.get(&3),
            Some(&LayoutRect {
                x: 0,
                y: 0,
                w: 100,
                h: 200,
            })
        );
        // `ctx.gap` is the configured gap, not a second copy of `general.gap`.
        assert_eq!(
            arranged.get(&4),
            Some(&LayoutRect {
                x: 105,
                y: 0,
                w: 300,
                h: 400,
            })
        );
    }

    #[test]
    fn arrange_rejects_an_array() {
        let (_config, result) = expect_config("arrange-array", r#"layout("bad", ctx => []);"#);
        let err = programs(&result)
            .arrange("bad", &two_windows())
            .unwrap_err();
        assert!(err.message.contains("not an array"), "{err}");
    }

    #[test]
    fn arrange_hidden_entries_are_explicit_and_validated() {
        for expression in ["null", "undefined", "{ hidden: true }"] {
            let (_, loaded) = expect_config(
                "hidden-entry",
                &format!(
                    "layout('stack', ctx => ({{ 3: {expression}, 4: {{ x: 0, y: 0, w: 10, h: 20 }} }}));"
                ),
            );
            let result = programs(&loaded).arrange("stack", &two_windows()).unwrap();
            assert_eq!(result.hidden, [3].into_iter().collect());
            assert_eq!(result.len(), 1);
            assert!(!result.is_empty());
        }
        for expression in [
            "{ hidden: 'yes' }",
            "{ get hidden() { throw Error('hidden getter'); } }",
        ] {
            let (_, loaded) = expect_config(
                "invalid-hidden",
                &format!("layout('stack', ctx => ({{ 3: {expression} }}));"),
            );
            let err = programs(&loaded)
                .arrange("stack", &two_windows())
                .unwrap_err();
            assert!(err.message.contains("hidden"), "{err}");
        }
    }

    #[test]
    fn arrange_rejects_non_window_keys_and_sizes() {
        let (_config, result) = expect_config(
            "arrange-keys",
            r#"
            layout("key", ctx => ({ width: { x: 0, y: 0, w: 10, h: 10 } }));
            layout("size", ctx => ({ 3: { x: 0, y: 0, w: 0, h: 10 } }));
            "#,
        );
        let err = programs(&result)
            .arrange("key", &two_windows())
            .unwrap_err();
        assert!(err.message.contains("non-window key"), "{err}");
        let err = programs(&result)
            .arrange("size", &two_windows())
            .unwrap_err();
        assert!(err.message.contains("non-positive size"), "{err}");
    }

    #[test]
    fn arrange_gets_state_options_and_relayout() {
        let (config, result) = expect_config(
            "arrange-state",
            r#"
            output("WL-1", { layout_options: { column_width: 240 } });
            layout("stateful", {
                setup: ctx => {
                    ctx.state.setups = (ctx.state.setups || 0) + 1;
                    ctx.relayout();
                },
                arrange: ctx => {
                    ctx.state.calls = (ctx.state.calls || 0) + 1;
                    ctx.relayout();
                    const width = ctx.options.column_width + ctx.state.calls;
                    return { 3: { x: 0, y: 0, w: width, h: 10 } };
                },
            });
            "#,
        );
        assert_eq!(config.layouts.len(), 1);

        let programs = programs(&result);
        let context = two_windows();
        // `setup()` runs once, at load time, and `relayout()` was called.
        assert!(programs.take_relayout());
        assert!(!programs.take_relayout());

        // `ctx.state` persists between calls; `ctx.options` comes from the
        // matching `output()` entry.
        let first = programs.arrange("stateful", &context).unwrap();
        assert_eq!(first.get(&3).map(|rect| return rect.w), Some(241));
        assert!(programs.take_relayout());
        let second = programs.arrange("stateful", &context).unwrap();
        assert_eq!(second.get(&3).map(|rect| return rect.w), Some(242));

        // A layout without an `insert` hook leaves placement to the manager.
        assert_eq!(
            programs
                .insert("stateful", &context, &layout_entry())
                .unwrap(),
            None
        );
    }

    #[test]
    fn handles_fullscreen_is_reported() {
        let (_config, result) = expect_config(
            "arrange-fullscreen",
            r#"
            layout("covers", { arrange: ctx => ({}), handles_fullscreen: true });
            layout("plain", ctx => ({}));
            "#,
        );
        let programs = programs(&result);
        assert!(programs.handles_fullscreen("covers"));
        assert!(!programs.handles_fullscreen("plain"));
        assert!(programs.has("plain"));
        assert_eq!(programs.names().collect::<Vec<_>>(), ["covers", "plain"]);
    }

    #[test]
    fn handles_maximize_is_reported() {
        let (_config, result) = expect_config(
            "arrange-maximize",
            r#"
            layout("scrolling", { arrange: ctx => ({}), handles_maximize: true });
            layout("plain", ctx => ({}));
            "#,
        );
        let programs = programs(&result);
        assert!(programs.handles_maximize("scrolling"));
        assert!(!programs.handles_maximize("plain"));
    }

    #[test]
    fn arrange_sees_whether_its_workspace_is_active() {
        let (_config, result) = expect_config(
            "arrange-active",
            r#"
            layout("probe", {
                arrange: ctx => ({ 3: { x: 0, y: 0, w: ctx.workspace.active ? 1 : 2, h: 1 } }),
            });
            "#,
        );
        let programs = programs(&result);
        let mut context = two_windows();
        context.workspace.active = true;
        assert_eq!(
            programs
                .arrange("probe", &context)
                .unwrap()
                .get(&3)
                .unwrap()
                .w,
            1
        );
        context.workspace.active = false;
        assert_eq!(
            programs
                .arrange("probe", &context)
                .unwrap()
                .get(&3)
                .unwrap()
                .w,
            2
        );
    }

    #[test]
    fn maximize_effect_takes_booleans_and_toggle() {
        let (_config, result) = expect_config(
            "maximize-effect",
            r#"
            layout("over", {
                arrange: ctx => ({}),
                actions: {
                    on: ctx => ({ maximize: true }),
                    off: ctx => ({ maximize: false }),
                    flip: ctx => ({ maximize: "toggle" }),
                },
            });
            "#,
        );
        let programs = programs(&result);
        let context = layout_context();
        assert_eq!(
            programs
                .invoke_action("over", "on", &context, &[])
                .unwrap()
                .maximize,
            Some(MaximizeEffect::Set)
        );
        assert_eq!(
            programs
                .invoke_action("over", "off", &context, &[])
                .unwrap()
                .maximize,
            Some(MaximizeEffect::Clear)
        );
        assert_eq!(
            programs
                .invoke_action("over", "flip", &context, &[])
                .unwrap()
                .maximize,
            Some(MaximizeEffect::Toggle)
        );
    }

    #[test]
    fn a_runaway_layout_is_stopped() {
        let (_config, result) = expect_config(
            "arrange-runaway",
            r#"layout("slow", ctx => { while (true) {} });"#,
        );
        let err = programs(&result)
            .arrange("slow", &two_windows())
            .unwrap_err();
        assert!(err.message.contains("ran too long"), "{err}");
    }

    #[test]
    fn an_unknown_layout_is_an_error() {
        let (_config, result) =
            expect_config("arrange-unknown", r#"layout("known", ctx => ({}));"#);
        let programs = programs(&result);
        let err = programs.arrange("missing", &two_windows()).unwrap_err();
        assert!(err.message.contains("no layout named"), "{err}");
    }
}
