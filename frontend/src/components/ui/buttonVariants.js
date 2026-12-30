// Class map for Button / IconButton (Stage 2, Step A). Every variant reproduces one existing look exactly by
// emitting the class names that look already used; the CSS for them is unchanged in index.css.
// Shared with tools/ui-snap/codemods/button.mjs, which migrates call sites from this table.
export const BUTTON_VARIANTS = {
  chrome: { base: 'fs-chrome-btn', active: 'fs-chrome-btn--active' },
  toolbar: { base: 'fs-toolbar-button' },
  'toolbar-connection': { base: 'fs-toolbar-connection-btn' },
  viewer: { base: 'fs-viewer-button', tone: { primary: 'fs-viewer-button--primary' } },
  recovery: { base: 'fs-app-recovery__button', tone: { danger: 'fs-app-recovery__button--danger' } },
  'crash-retry': { base: 'fs-crash-boundary__retry' },
  stepper: { base: 'fs-stepper-btn' },
};

export const ICON_BUTTON_VARIANTS = {
  icon: {
    base: 'fs-icon-btn',
    tone: { success: 'fs-icon-btn--success', danger: 'fs-icon-btn--danger', accent: 'fs-icon-btn--accent' },
    wide: 'fs-icon-btn--wide',
    square: 'fs-icon-btn--square',
  },
  toolbar: { base: 'fs-toolbar-icon-button' },
};

// Class string for a variant + modifiers. No variant = no class (inline-styled call sites).
export function buttonClass(table, variant, tone, size, active, wide, square, className) {
  let out = '';
  if (variant) {
    const v = table[variant];
    if (!v) throw new Error(`unknown button variant "${variant}"`);
    out = v.base;
    if (tone && v.tone && v.tone[tone]) out += ` ${v.tone[tone]}`;
    if (size && v.size && v.size[size]) out += ` ${v.size[size]}`;
    if (active && v.active) out += ` ${v.active}`;
    if (wide && v.wide) out += ` ${v.wide}`;
    if (square && v.square) out += ` ${v.square}`;
  }
  if (className) out += ` ${className}`;
  return out.trim() || undefined;
}
