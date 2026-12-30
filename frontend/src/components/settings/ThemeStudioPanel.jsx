import React, { useEffect, useMemo, useRef, useState } from 'react';
import ThemeEditorDialog from './ThemeEditorDialog.jsx';
import ThemePreview from './ThemePreview.jsx';
import {
  BUILTIN_THEMES,
  resolveTheme,
  resolveThemeId,
  getCustomThemes,
  saveCustomTheme,
  deleteCustomTheme,
  getStoredActiveThemeId,
  getStoredDensity,
  getStoredAppearance,
  setAppearance,
  setActiveTheme,
  setDensity,
  exportThemeToJson,
  importThemeFromJson,
  SYSTEM_THEME_ID,
  systemThemeLabel,
  watchSystemTheme,
  ZOOM_STEPS,
} from '../../theme/themeEngine.js';
import { SettingsGroup, SettingsRow } from '../../pages/settings/SettingField.jsx';
import { Button } from '../ui/Button.jsx';
import { useDialogs } from '../../dialogs/DialogProvider.jsx';

const SHOWN = {
  all: ['All', () => true],
  dark: ['Dark', (t) => t.mode === 'dark'],
  light: ['Light', (t) => t.mode === 'light'],
  own: ['Yours', (t) => t.isCustom],
};

export function Choices({ label, options, value, onChange }) {
  return (
    <div className="fs-segments" role="group" aria-label={label}>
      {options.map(([id, name]) => (
        <Button key={id} variant="chrome" active={value === id} aria-pressed={value === id} onClick={() => onChange(id)}>{name}</Button>
      ))}
    </div>
  );
}

/** Themes as small pictures to pick from; `onPick` gets the id. */
export function ThemeTiles({ themes, value, onPick }) {
  return (
    <div className="fs-theme-tiles" role="radiogroup" aria-label="Theme">
      {themes.map((theme) => (
        <label key={theme.id} className="fs-theme-tile">
          <input type="radio" name="fs-theme" value={theme.id} checked={value === theme.id} onChange={() => onPick(theme.id)} />
          <ThemePreview theme={theme} />
          <span title={theme.name}>{theme.name}</span>
        </label>
      ))}
    </div>
  );
}

export default function ThemeStudioPanel({
  client,
  themeMode,
  onThemeChanged,
  onDensityChanged,
}) {
  const dialogs = useDialogs();
  const fileRef = useRef(null);
  const [localThemeId, setActiveThemeId] = useState(() => getStoredActiveThemeId());
  const activeThemeId = themeMode ? resolveThemeId(themeMode) : localThemeId;
  const [systemTheme, setSystemTheme] = useState(() => resolveTheme(SYSTEM_THEME_ID));
  const [activeDensity, setActiveDensity] = useState(() => getStoredDensity());
  const [appearance, setAppearanceState] = useState(() => getStoredAppearance());
  const changeAppearance = (patch) => setAppearanceState(setAppearance(patch));
  const [customThemes, setCustomThemes] = useState(() => getCustomThemes());
  const [shown, setShown] = useState('all');
  const [editor, setEditor] = useState(null);
  const [message, setMessage] = useState({ text: '' });

  const allThemes = useMemo(() => [...BUILTIN_THEMES, ...customThemes], [customThemes]);
  const activeTheme = activeThemeId === SYSTEM_THEME_ID ? systemTheme : resolveTheme(activeThemeId, customThemes);
  const tiles = [
    ...(shown === 'all' ? [{ ...systemTheme, id: SYSTEM_THEME_ID, name: systemThemeLabel() }] : []),
    ...allThemes.filter(SHOWN[shown][1]),
  ];

  useEffect(() => {
    const update = () => setSystemTheme(resolveTheme(SYSTEM_THEME_ID));
    update();
    return watchSystemTheme(update);
  }, []);

  const activate = async (idOrTheme, density = activeDensity) => {
    const id = idOrTheme.id ?? idOrTheme;
    setActiveThemeId(id);
    await setActiveTheme(idOrTheme, client, density);
    onThemeChanged?.(id);
  };

  const saveAndActivate = async (theme) => {
    const saved = await saveCustomTheme(theme, client);
    setCustomThemes(getCustomThemes());
    await activate(saved);
    setMessage({ text: `"${saved.name}" is saved and in use.` });
  };

  const changeDensity = async (density) => {
    setActiveDensity(density);
    await setDensity(density, client);
    onDensityChanged?.(density);
  };

  const removeActive = async () => {
    const confirmed = await dialogs.confirm({
      title: 'Delete theme',
      message: `Deletes "${activeTheme.name}". This cannot be undone.`,
      confirmLabel: 'Delete',
      cancelLabel: 'Cancel',
      tone: 'danger',
    });
    if (!confirmed) return;
    try {
      setCustomThemes(await deleteCustomTheme(activeTheme.id, client));
      setActiveThemeId(getStoredActiveThemeId());
      onThemeChanged?.(getStoredActiveThemeId());
      setMessage({ text: 'Theme deleted.' });
    } catch (err) {
      setMessage({ error: true, text: `Could not delete the theme: ${err.message}` });
    }
  };

  const exportActive = () => {
    const url = URL.createObjectURL(new Blob([exportThemeToJson(activeTheme)], { type: 'application/json' }));
    const link = document.createElement('a');
    link.href = url;
    link.download = `${activeTheme.id || 'theme'}.json`;
    link.click();
    URL.revokeObjectURL(url);
    setMessage({ text: `"${activeTheme.name}" is saved as a file.` });
  };

  const importFile = async (event) => {
    const file = event.target.files?.[0];
    event.target.value = '';
    if (!file) return;
    try {
      const theme = importThemeFromJson(await file.text());
      // Another theme of yours with this id stays: a file from somebody else may carry the same one.
      const same = getCustomThemes().find((own) => own.id === theme.id);
      if (same && exportThemeToJson(same) !== exportThemeToJson(theme)) theme.id = `custom-${Date.now()}`;
      await saveAndActivate(theme);
    } catch (err) {
      setMessage({ error: true, text: `Could not open the theme: ${err.message}` });
    }
  };

  return (
    <><SettingsGroup title="Theme">
      <Choices label="Themes shown" value={shown} onChange={setShown}
        options={Object.entries(SHOWN).filter(([id]) => id !== 'own' || customThemes.length > 0).map(([id, [name]]) => [id, name])} />
      <ThemeTiles themes={tiles} value={activeThemeId} onPick={(id) => activate(id === SYSTEM_THEME_ID ? id : tiles.find((theme) => theme.id === id))} />
      <div className="fs-settings-buttons">
        <Button variant="chrome" onClick={() => setEditor({ ...activeTheme, id: undefined, isCustom: false, source: activeTheme.id, name: 'My theme' })}>Make your own...</Button>
        {activeTheme.isCustom && <Button variant="chrome" onClick={() => setEditor(activeTheme)}>Change this one...</Button>}
        {activeTheme.isCustom && <Button variant="chrome" onClick={removeActive}>Delete this one...</Button>}
        <Button variant="chrome" onClick={() => fileRef.current.click()}>Open theme file...</Button>
        <input ref={fileRef} type="file" accept=".json" hidden tabIndex={-1} aria-label="Theme file" onChange={importFile} />
        <Button variant="chrome" onClick={exportActive}>Save theme file...</Button>
        <span role={message.error ? 'alert' : 'status'}>{message.text}</span>
      </div>

    </SettingsGroup><SettingsGroup title="Size and shape">
      <SettingsRow label="Row spacing">
        <Choices label="Row spacing" value={activeDensity} onChange={changeDensity} options={[['standard', 'Normal'], ['compact', 'Tight']]} />
      </SettingsRow>
      <SettingsRow label="Size of everything" help="Text, buttons and rows. Automatic makes them bigger in a big window.">
        <select className="fs-select" aria-label="Size of everything" value={appearance.zoom} onChange={(event) => changeAppearance({ zoom: Number(event.target.value) })}>
          {ZOOM_STEPS.map((percent) => <option key={percent} value={percent}>{percent ? `${percent} %` : 'Automatic'}</option>)}
        </select>
      </SettingsRow>
      <SettingsRow label="Text size">
        <Choices label="Text size" value={appearance.textSize} onChange={(textSize) => changeAppearance({ textSize })}
          options={[['small', 'Small'], ['standard', 'Normal'], ['large', 'Large']]} />
      </SettingsRow>
      <SettingsRow label="Corners">
        <Choices label="Corners" value={appearance.corners} onChange={(corners) => changeAppearance({ corners })}
          options={[['sharp', 'Sharp'], ['standard', 'Normal'], ['round', 'Round']]} />
      </SettingsRow>

    </SettingsGroup>
      {editor && (
        <ThemeEditorDialog
          initial={editor}
          original={activeTheme}
          density={activeDensity}
          themes={allThemes}
          onClose={() => setEditor(null)}
          onSave={async (theme) => {
            await saveAndActivate(theme);
            setEditor(null);
          }}
        />
      )}
    </>
  );
}
