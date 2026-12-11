// Scrolling columns inspired by niri. Run with:
// poly --config docs/examples/scrolling.js
//
// Each column has a stable object holding its width, members and selected
// window. Rust owns the flat participant order; actions return permutations of
// that order. ctx.window_order preserves grouping during minimize/fullscreen.
// Columns normally split their height between windows; Win+T toggles a column
// to showing just its selected window (no separate tab bar is drawn).

const MIN_COLUMN_WIDTH = 160;
const RESIZE_STEP = 64;

function clamp(value, low, high) {
  return Math.max(low, Math.min(value, high));
}

function defaultWidth(area) {
  return Math.max(1, Math.floor(area.w * 0.5));
}

function newColumn(id, width) {
  return { members: [id], width, active: id, tabbed: false };
}

function stateFor(ctx) {
  const workspaces = ctx.state.workspaces || (ctx.state.workspaces = {});
  let state = workspaces[ctx.workspace.id];
  if (!state) {
    state = { offset: 0, columns: [] };
    workspaces[ctx.workspace.id] = state;
  }
  return state;
}

function syncColumns(ctx, state) {
  const order = ctx.window_order.length ? ctx.window_order : ctx.windows.map(w => w.id);
  const rank = new Map(order.map((id, index) => [id, index]));
  const known = new Set();
  state.columns = state.columns.filter(column => {
    column.members = column.members.filter(id => rank.has(id) && !known.has(id));
    column.members.forEach(id => known.add(id));
    column.members.sort((a, b) => rank.get(a) - rank.get(b));
    return column.members.length > 0;
  });
  for (const id of order) {
    if (!known.has(id)) {
      state.columns.push(newColumn(id, defaultWidth(ctx.output.work_area)));
    }
  }
  state.columns.sort((a, b) => rank.get(a.members[0]) - rank.get(b.members[0]));
}

function measure(ctx, state) {
  syncColumns(ctx, state);
  const windows = new Map(ctx.windows.map(w => [w.id, w]));
  const area = ctx.output.work_area;
  const columns = [];
  let total = 0;
  for (const model of state.columns) {
    const members = model.members.filter(id => windows.has(id));
    if (!members.length) continue;
    if (ctx.workspace.active && members.includes(ctx.focused)) model.active = ctx.focused;
    const active = members.includes(model.active) ? model.active : members[0];
    // Honor the largest client minimum within a column. If it exceeds the
    // viewport, reveal the leading edge rather than oscillating between edges.
    const minimum = Math.max(Math.min(MIN_COLUMN_WIDTH, area.w), ...members.map(id => windows.get(id).min_size.w));
    const maximum = Math.max(minimum, area.w);
    const stored = clamp(model.width, minimum, maximum);
    const maximized = members.some(id => windows.get(id).maximized);
    const width = maximized ? maximum : stored;
    columns.push({ model, members, active, left: total, width });
    total += width + ctx.gap;
  }
  return { columns, total: Math.max(0, total - ctx.gap) };
}

function columnIndex(columns, id) {
  return columns.findIndex(column => column.members.includes(id));
}

function viewport(ctx, state, columns, total) {
  const area = ctx.output.work_area;
  const maxOffset = Math.max(0, total - area.w);
  let offset = clamp(state.offset, 0, maxOffset);
  if (ctx.workspace.active) {
    const column = columns[columnIndex(columns, ctx.focused)];
    if (column) {
      if (column.width > area.w || column.left < offset) offset = column.left;
      else if (column.left + column.width > offset + area.w) offset = column.left + column.width - area.w;
    }
    state.offset = offset = clamp(offset, 0, maxOffset);
  }
  return offset;
}

function orderEffect(ctx, state) {
  const present = new Set(ctx.windows.map(w => w.id));
  return { order: state.columns.flatMap(column => column.members).filter(id => present.has(id)), relayout: true };
}

function focusColumn(ctx, delta, absolute) {
  const { columns } = measure(ctx, stateFor(ctx));
  const index = columnIndex(columns, ctx.focused);
  const target = absolute === "first" ? 0 : absolute === "last" ? columns.length - 1 : index < 0 ? 0 : index + delta;
  return columns[target] ? { focus: columns[target].active } : null;
}

function withinColumn(ctx, delta, move) {
  const state = stateFor(ctx);
  const { columns } = measure(ctx, state);
  const column = columns[columnIndex(columns, ctx.focused)];
  if (!column) return null;
  const index = column.members.indexOf(ctx.focused);
  const target = column.members[index + delta];
  if (target === undefined) return null;
  if (!move) return { focus: target };
  const members = column.model.members;
  const a = members.indexOf(ctx.focused), b = members.indexOf(target);
  [members[a], members[b]] = [members[b], members[a]];
  return orderEffect(ctx, state);
}

function moveColumn(ctx, delta) {
  const state = stateFor(ctx);
  const { columns } = measure(ctx, state);
  const index = columnIndex(columns, ctx.focused);
  if (index < 0 || !columns[index + delta]) return null;
  const a = state.columns.indexOf(columns[index].model);
  const b = state.columns.indexOf(columns[index + delta].model);
  [state.columns[a], state.columns[b]] = [state.columns[b], state.columns[a]];
  return orderEffect(ctx, state);
}

function consume(ctx) {
  const state = stateFor(ctx);
  const { columns } = measure(ctx, state);
  const index = columnIndex(columns, ctx.focused);
  if (index < 0 || !columns[index + 1]) return null;
  const source = columns[index + 1].model;
  const id = columns[index + 1].members[0];
  source.members.splice(source.members.indexOf(id), 1);
  columns[index].model.members.push(id);
  state.columns = state.columns.filter(column => column.members.length);
  return orderEffect(ctx, state);
}

function expel(ctx) {
  const state = stateFor(ctx);
  const { columns } = measure(ctx, state);
  const column = columns[columnIndex(columns, ctx.focused)];
  if (!column || column.members.length < 2) return null;
  const model = column.model;
  model.members.splice(model.members.indexOf(ctx.focused), 1);
  state.columns.splice(state.columns.indexOf(model) + 1, 0, newColumn(ctx.focused, model.width));
  return orderEffect(ctx, state);
}

// Keyboard calls carry a relative delta. Pointer calls carry an absolute delta
// from the press plus begin/update/end/cancel, so clamping never causes drift.
function resizeColumn(ctx, args) {
  const state = stateFor(ctx);
  const { columns } = measure(ctx, state);
  const column = columns[columnIndex(columns, ctx.focused)];
  if (!column) return null;
  const model = column.model;
  const phase = args[1];
  if (phase === "begin") {
    model.resize = { width: model.width, maximized: ctx.windows.some(w => w.id === ctx.focused && w.maximized) };
    return null;
  }
  if (phase === "cancel") {
    if (!model.resize) return null;
    model.width = model.resize.width;
    const maximize = model.resize.maximized;
    delete model.resize;
    return { maximize, relayout: true };
  }
  if (phase === "end") {
    delete model.resize;
    return null;
  }
  const delta = args[0] === undefined ? RESIZE_STEP : Number(args[0]);
  if (!Number.isFinite(delta)) return null;
  const base = phase === "update" && model.resize ? model.resize.width : model.width;
  model.width = clamp(base + delta, Math.min(MIN_COLUMN_WIDTH, ctx.output.work_area.w), ctx.output.work_area.w);
  return { maximize: false, relayout: true };
}

config({ general: { mod_key: "Super", gap: 8 }, input: { keyboard: { layout: "us" } } });
bind("Mod+Q", "close-window");
bind("Mod+Return", { spawn: ["foot"] });
bind("Mod+MouseLeft", "move-window");
bind("Mod+MouseRight", "resize-window");
bind("Mod+Space", "toggle-floating");
bind("Mod+F", "toggle-fullscreen");

layout("scrolling", {
  handles_maximize: true,
  arrange(ctx) {
    const state = stateFor(ctx);
    const { columns, total } = measure(ctx, state);
    const offset = viewport(ctx, state, columns, total);
    const area = ctx.output.work_area;
    const result = {};
    const windows = new Map(ctx.windows.map(w => [w.id, w]));
    for (const column of columns) {
      const shown = column.model.tabbed ? [column.active] : column.members;
      const gap = shown.length > 1 ? Math.min(ctx.gap, Math.max(0, Math.floor((area.h - shown.length) / (shown.length - 1)))) : 0;
      const available = Math.max(shown.length, area.h - gap * (shown.length - 1));
      let y = area.y;
      shown.forEach((id, index) => {
        const height = Math.max(windows.get(id).min_size.h, Math.floor(available * (index + 1) / shown.length) - Math.floor(available * index / shown.length));
        result[id] = { x: Math.round(area.x + column.left - offset), y, w: column.width, h: height };
        y += height + gap;
      });
      for (const id of column.members) {
        if (!(id in result)) result[id] = { hidden: true };
      }
    }
    return result;
  },
  actions: {
    "focus-left": ctx => focusColumn(ctx, -1),
    "focus-right": ctx => focusColumn(ctx, 1),
    "focus-first": ctx => focusColumn(ctx, 0, "first"),
    "focus-last": ctx => focusColumn(ctx, 0, "last"),
    "focus-up": ctx => withinColumn(ctx, -1, false),
    "focus-down": ctx => withinColumn(ctx, 1, false),
    "move-window-up": ctx => withinColumn(ctx, -1, true),
    "move-window-down": ctx => withinColumn(ctx, 1, true),
    "move-column-left": ctx => moveColumn(ctx, -1),
    "move-column-right": ctx => moveColumn(ctx, 1),
    "consume-window-into-column": consume,
    "expel-window-from-column": expel,
    "resize-column": resizeColumn,
    "maximize-column": ctx => ({ maximize: "toggle" }),
    "toggle-column-tabbed-display"(ctx) {
      const state = stateFor(ctx);
      const { columns } = measure(ctx, state);
      const column = columns[columnIndex(columns, ctx.focused)];
      if (!column) return null;
      column.model.tabbed = !column.model.tabbed;
      return { relayout: true };
    },
    "center-column"(ctx) {
      const state = stateFor(ctx);
      const { columns, total } = measure(ctx, state);
      const column = columns[columnIndex(columns, ctx.focused)];
      if (!column) return null;
      state.offset = clamp(column.left + column.width / 2 - ctx.output.work_area.w / 2, 0, Math.max(0, total - ctx.output.work_area.w));
      return { relayout: true };
    },
  },
  keybinds: {
    "Mod+Left": "focus-left",
    "Mod+Right": "focus-right",
    "Mod+Up": "focus-up",
    "Mod+Down": "focus-down",
    "Mod+Home": "focus-first",
    "Mod+End": "focus-last",
    "Mod+Shift+Left": { action: "move-column-left", key_repeat: false },
    "Mod+Shift+Right": { action: "move-column-right", key_repeat: false },
    "Mod+Shift+Up": { action: "move-window-up", key_repeat: false },
    "Mod+Shift+Down": { action: "move-window-down", key_repeat: false },
    "Mod+BracketLeft": { action: "consume-window-into-column", key_repeat: false },
    "Mod+BracketRight": { action: "expel-window-from-column", key_repeat: false },
    "Mod+T": { action: "toggle-column-tabbed-display", key_repeat: false },
    "Mod+Minus": ["resize-column", "-64"],
    "Mod+Equal": ["resize-column", "64"],
    "Mod+W": "center-column",
    "Mod+Shift+F": { action: "maximize-column", key_repeat: false },
  },
  insert(ctx, window) {
    const state = stateFor(ctx);
    syncColumns(ctx, state);
    const index = columnIndex(state.columns, ctx.focused);
    const at = index < 0 ? state.columns.length : index + 1;
    const previous = state.columns[at - 1];
    state.columns.splice(at, 0, newColumn(window.id, defaultWidth(ctx.output.work_area)));
    if (!previous) return 1;
    const members = new Set(previous.members);
    let position = 0;
    ctx.windows.forEach((existing, index) => { if (members.has(existing.id)) position = index + 1; });
    return position + 1;
  },
});
default_layout("scrolling");
