// Free placement with an explicit, one-shot cascade action.
// Try: poly --config docs/examples/floating.js
// Mod+C cascades the participants; later pointer moves keep their positions.

config({ general: { mod_key: "Super" } });

layout("free", {
  kind: "floating",
  setup(ctx) {
    ctx.state.cascade = {};
  },
  arrange(ctx) {
    if (!ctx.state.cascade[ctx.workspace.id]) return {};
    delete ctx.state.cascade[ctx.workspace.id];
    const area = ctx.output.work_area;
    const result = {};
    ctx.windows.forEach((window, index) => {
      const w = Math.max(1, Math.min(window.w, area.w));
      const h = Math.max(1, Math.min(window.h, area.h));
      const offset = (index % 8) * 32;
      result[window.id] = {
        x: area.x + Math.min(offset, area.w - w),
        y: area.y + Math.min(offset, area.h - h),
        w,
        h,
      };
    });
    return result;
  },
  actions: {
    cascade(ctx) {
      ctx.state.cascade[ctx.workspace.id] = true;
      return { relayout: true };
    },
  },
  keybinds: { "Mod+C": "cascade" },
  insert(ctx, window) {
    return ctx.windows.length + 1;
  },
});

default_layout("free");
bind("Mod+Return", { spawn: ["foot"] });
bind("Mod+Q", "close-window");
bind("Mod+MouseLeft", "move-window");
bind("Mod+MouseRight", "resize-window");
bind("Mod+Space", "toggle-floating");
bind("Mod+F", "toggle-fullscreen");
bind("Mod+Tab", "cycle-layout");
bind("Mod+1", { focus_workspace: 1 });
bind("Mod+2", { focus_workspace: 2 });
bind("Mod+R", "reload-config");
