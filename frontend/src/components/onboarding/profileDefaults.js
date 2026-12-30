import { SYSTEM_THEME_ID } from '../../theme/themeEngine.js';

// First-run defaults per settings level (Skip uses simple). Every value maps to a setting the app already reads.
export const profileDefaults = {
  simple: { settingsMode: 'simple', themeMode: SYSTEM_THEME_ID, closeToTrayWhenIdle: false },
  advanced: { settingsMode: 'advanced', themeMode: SYSTEM_THEME_ID, closeToTrayWhenIdle: false },
};
