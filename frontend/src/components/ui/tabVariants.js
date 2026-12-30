// Class map for Tab (Stage 2, Step A). Every variant emits the class names that tab look already uses; the CSS is
// unchanged. Shared with tools/ui-snap/codemods/migrate.mjs.
export const TAB_VARIANTS = {
  dock: { base: 'fs-chrome-btn', active: 'fs-chrome-btn--active' }, // bottom dock tabs (same classes as Button chrome)
  'settings-nav': { base: 'fs-settings-nav__item', active: 'active' },
  'view-nav': { base: '', active: 'active' }, // top bar Workbench / Settings / Stats
};
