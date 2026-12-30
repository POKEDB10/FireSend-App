// Class map for Input / Textarea / Select (Stage 2, Step A). Every variant emits the class names that look already
// uses; the CSS is unchanged. Shared with tools/ui-snap/codemods/migrate.mjs.
export const INPUT_VARIANTS = {
  input: { base: 'fs-input', size: { lg: 'fs-input--lg' } },
  'dock-search': { base: 'fs-dock-search' },
  'address-bar': { base: 'fs-address-bar__input' },
  settings: { base: 'fs-settings-input' },
  stepper: { base: 'fs-stepper-input' },
};

export const TEXTAREA_VARIANTS = {
  input: { base: 'fs-input' },
};

export const SELECT_VARIANTS = {
  select: { base: 'fs-select' },
  settings: { base: 'fs-settings-select' },
  input: { base: 'fs-input' },
  'toolbar-theme': { base: 'fs-toolbar-theme-select' },
};
