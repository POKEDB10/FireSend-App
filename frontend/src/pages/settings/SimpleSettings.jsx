import { memo, useState } from 'react';
import { useSettingsActions } from './settingsActions.jsx';
import { fieldMatches, SettingField, SettingsGroup, SettingsRow, visibleFields } from './SettingField.jsx';
import { desktopClient } from '../../client/desktopClient.js';
import { Choices, ThemeTiles } from '../../components/settings/ThemeStudioPanel.jsx';
import { Button } from '../../components/ui/Button.jsx';
import { usePlatform } from '../../hooks/usePlatform.js';
import {
  BUILTIN_THEMES, getCustomThemes, getStoredActiveThemeId, getStoredAppearance, getStoredDensity, resolveTheme, resolveThemeId, setActiveTheme, setAppearance,
  SYSTEM_THEME_ID, systemThemeLabel,
} from '../../theme/themeEngine.js';

/** The few settings most people look for, in plain words. Everything else is under Advanced. */
export function SimpleSettings({
  client = desktopClient,
  settings,
  transferSettings,
  themeMode,
  onThemeModeChange,
  onUpdateSetting,
  onUpdateTransferSetting,
  onUpdatePref,
  onApplyPreset,
  onSaveNow,
  onShowAdvanced,
  prefs = {},
  searchQuery = '',
}) {
  const platform = usePlatform(client);
  const query = searchQuery.trim().toLowerCase();
  const actions = useSettingsActions({ transferSettings, onUpdateTransferSetting, onApplyPreset, onSaveNow });
  const [textSize, setTextSize] = useState(() => getStoredAppearance().textSize);
  const shownTheme = themeMode || settings?.themeMode;
  const activeThemeId = shownTheme ? resolveThemeId(shownTheme) : getStoredActiveThemeId();
  const themes = [{ ...resolveTheme(SYSTEM_THEME_ID), id: SYSTEM_THEME_ID, name: systemThemeLabel() }, ...BUILTIN_THEMES, ...getCustomThemes()];

  // A row from the schema, or null when the search does not mean it.
  const setting = (key) => {
    const field = visibleFields.find((f) => f.key === key);
    if (!field || !fieldMatches(field, query)) return null;
    const [values, update] = { desktop: [settings, onUpdateSetting], transfer: [transferSettings, onUpdateTransferSetting], page: [prefs, onUpdatePref] }[field.store];
    return <SettingField key={key} field={field} value={values?.[key]} onChange={(value) => update(key, value)} platform={platform} />;
  };
  // `words` are found by the search too.
  const row = ({ key, words, label, help, htmlFor, control }) => (
    `${label} ${help ?? ''} ${words}`.toLowerCase().includes(query)
      ? <SettingsRow key={key} label={label} help={help} htmlFor={htmlFor}>{control}</SettingsRow> : null);
  const action = (key) => row(actions.find((entry) => entry.key === key));

  const pickTheme = async (id) => {
    await setActiveTheme(id === SYSTEM_THEME_ID ? id : themes.find((theme) => theme.id === id), client, getStoredDensity());
    onThemeModeChange?.(id);
  };

  const groups = [
    ['Look', [
      'theme appearance colours colors dark light'.includes(query) && <ThemeTiles key="theme" themes={themes} value={activeThemeId} onPick={pickTheme} />,
      row({
        key: 'text',
        words: 'font',
        label: 'Text size',
        control: (
          <Choices label="Text size" value={textSize} options={[['small', 'Small'], ['standard', 'Normal'], ['large', 'Large']]}
            onChange={(size) => setTextSize(setAppearance({ textSize: size }).textSize)} />
        ),
      }),
      setting('showHidden'),
    ]],
    ['Transfers', [action('preset'), action('conflict'), setting('integrityVerifySha256'), setting('notifications')]],
    ['FireSend', [setting('reconnectOnStart'), setting('closeToTrayWhenIdle'), action('update'), action('backup')]],
  ].map(([title, rows]) => [title, rows.filter(Boolean)]).filter(([, rows]) => rows.length > 0);

  return (
    <div className="fs-settings-panel fs-settings-panel--simple">
      {groups.map(([title, rows]) => <SettingsGroup key={title} title={title}>{rows}</SettingsGroup>)}
      {groups.length === 0 && <p className="fs-settings-empty">No setting matches &ldquo;{searchQuery}&rdquo; here.</p>}
      <div className="fs-settings-buttons">
        <Button variant="chrome" onClick={onShowAdvanced}>{query ? 'Search all settings' : 'Show all settings'}</Button>
      </div>
    </div>
  );
}

export default memo(SimpleSettings);
