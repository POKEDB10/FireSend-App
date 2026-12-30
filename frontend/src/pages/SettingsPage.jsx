import { memo, useCallback, useEffect, useRef, useState } from 'react';
import AppIcon from '../components/AppIcon.jsx';
import { Button } from '../components/ui/Button.jsx';
import SettingsHeader from './settings/SettingsHeader.jsx';
import SimpleSettings from './settings/SimpleSettings.jsx';
import AdvancedSettings from './settings/AdvancedSettings.jsx';
import { applyPerformancePrefs, writePerformancePrefs } from '../services/performancePrefs.js';
import { PREF_DEFAULTS, prefsStored, setPrefs, usePrefs } from '../services/prefs.js';
import { useSettingsMode, writeSettingsMode } from '../services/settingsMode.js';
import { setAppearance, setDensity, SYSTEM_THEME_ID } from '../theme/themeEngine.js';

const isEmpty = (object) => Object.keys(object).length === 0;

function changedKeys(now, saved) {
  return Object.fromEntries(Object.entries(now).filter(([key, value]) => JSON.stringify(value) !== JSON.stringify(saved[key])));
}

export function SettingsPage({
  client,
  themeMode,
  onThemeModeChange,
  onBack,
  onLog,
}) {
  const mode = useSettingsMode();

  const [searchQuery, setSearchQuery] = useState('');
  const [settings, setSettings] = useState(null);
  const [transferSettings, setTransferSettings] = useState(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [saveStatus, setSaveStatus] = useState('idle'); // 'idle' | 'saving' | 'unsaved' | 'saved'
  const [cacheCleaning, setCacheCleaning] = useState(false);

  // What the page shows now, and what of it is stored: { settings, transferSettings }.
  const latestRef = useRef({});
  const savedRef = useRef(null);
  const savingRef = useRef(Promise.resolve());

  const loadAll = useCallback(async () => {
    setLoading(true);
    setLoadError('');
    try {
      const [desktop, transfer] = await Promise.all([
        client.settings.get(),
        client.transferSettings.get(),
      ]);
      setSettings(desktop || {});
      setTransferSettings(transfer || {});
      savedRef.current = { settings: desktop || {}, transferSettings: transfer || {} };
      setSaveStatus('idle');
    } catch (err) {
      setLoadError(String(err?.message || err));
      onLog?.(`Failed to load settings: ${String(err?.message || err)}`, 'err');
    } finally {
      setLoading(false);
    }
  }, [client, onLog]);

  useEffect(() => {
    loadAll().catch(() => {});
  }, [loadAll]);

  // Only what was changed here is sent: the page's copy is as old as the page, and the theme (or another window) may have
  // stored something newer since.
  // One save after the other, so each sends what differs from what is really stored. Rejects when it could not be stored.
  const save = useCallback(() => {
    const run = async () => {
      const before = savedRef.current;
      const now = latestRef.current;
      if (!before || !now.settings || !now.transferSettings) return;
      const send = async (half, set) => {
        const patch = changedKeys(now[half], before[half]);
        if (isEmpty(patch)) return false;
        setSaveStatus('saving');
        const saved = await set(patch);
        savedRef.current = { ...savedRef.current, [half]: now[half] };
        if (half === 'settings') {
          writePerformancePrefs({
            lowResourceMode: !!saved.lowResourceMode,
            forceReducedMotion: !!saved.forceReducedMotion,
            systemStatsDefault: !!saved.systemStatsEnabled,
          });
          applyPerformancePrefs();
        }
        return true;
      };
      const sent = await Promise.allSettled([
        send('settings', (patch) => client.settings.set(patch)),
        send('transferSettings', (patch) => client.transferSettings.set(patch)),
      ]);
      const failed = sent.find(({ status }) => status === 'rejected');
      if (failed) {
        // Sent again with the next change.
        setSaveStatus('unsaved');
        onLog?.(`Autosave failed: ${String(failed.reason?.message || failed.reason)}`, 'err');
        throw failed.reason;
      }
      if (sent.some(({ value }) => value)) setSaveStatus('saved');
    };
    savingRef.current = savingRef.current.then(run, run);
    return savingRef.current;
  }, [client.settings, client.transferSettings, onLog]);

  useEffect(() => {
    latestRef.current = { settings, transferSettings };
    const saved = savedRef.current;
    if (loading || !settings || !transferSettings || !saved) return undefined;
    if (isEmpty(changedKeys(settings, saved.settings)) && isEmpty(changedKeys(transferSettings, saved.transferSettings))) return undefined;
    setSaveStatus('unsaved');
    const timer = setTimeout(() => save().catch(() => {}), 600);
    return () => clearTimeout(timer);
  }, [loading, settings, transferSettings, save]);

  // Leaving the page within those 600 ms must not drop the last change.
  useEffect(() => () => { save().catch(() => {}); }, [save]);

  // For a backup: everything changed so far is stored, or it fails.
  const saveNow = useCallback(async () => {
    await save();
    await prefsStored();
  }, [save]);

  const updateSetting = useCallback((key, value) => {
    setSettings((prev) => ({ ...prev, [key]: value }));
  }, []);

  const updateTransferSetting = useCallback((key, value) => {
    setTransferSettings((prev) => ({ ...prev, [key]: value }));
  }, []);

  const prefs = usePrefs();
  const updatePref = useCallback((key, value) => {
    setPrefs({ [key]: value })?.catch((err) => onLog?.(`Autosave failed: ${String(err?.message || err)}`, 'err'));
  }, [onLog]);

  const applyPreset = useCallback((preset) => {
    if (!preset) return;
    if (preset.transfers) {
      setTransferSettings((prev) => ({ ...prev, ...preset.transfers }));
    }
    if (preset.desktop) {
      setSettings((prev) => ({ ...prev, ...preset.desktop }));
    }
    onLog?.(`Applied ${preset.label} performance configuration`, 'ok');
  }, [onLog]);

  const handleClearPreviewCache = useCallback(async () => {
    setCacheCleaning(true);
    try {
      await client.viewer.cleanupTemp({ all: true });
      onLog?.('Cleaned remote temporary media preview cache', 'ok');
    } catch (err) {
      onLog?.(`Failed to clear cache: ${String(err?.message || err)}`, 'warn');
    } finally {
      setCacheCleaning(false);
    }
  }, [client.viewer, onLog]);

  const handleResetFactoryDefaults = useCallback(async () => {
    setLoading(true);
    await savingRef.current.catch(() => {});
    savedRef.current = latestRef.current; // a change that is not stored yet is dropped too
    try {
      const saved = await client.settings.set({
        closeToTrayWhenIdle: false,
        themeMode: 'system',
        taskbarProgressEnabled: true,
        preventSystemSleepDuringTransfer: true,
        archiveDefaultFormat: 'zip',
        viewerLargeFileBehavior: 'ask',
        lowResourceMode: false,
        forceReducedMotion: false,
        reconnectOnStart: false,
        filesizeDisplayFormat: 'auto',
        datetimeDisplayFormat: 'locale',
        systemStatsEnabled: false,
        archiveCompressionLevel: 3, // what the ZIP writer uses when nothing is set
      });
      // Same as autosave: the window reads these two from local storage.
      writePerformancePrefs({
        lowResourceMode: !!saved?.lowResourceMode,
        forceReducedMotion: !!saved?.forceReducedMotion,
        systemStatsDefault: !!saved?.systemStatsEnabled,
      });
      applyPerformancePrefs();
      setAppearance({ textSize: 'standard', corners: 'standard', zoom: 0 });
      await setPrefs(PREF_DEFAULTS);
      await setDensity('standard', { settings: client.settings });
      await client.transferSettings.resetDefaults();
      // The theme default is the system theme: apply it now and store it as the active theme too, or the old
      // activeThemeId wins at the next start.
      await onThemeModeChange?.(SYSTEM_THEME_ID);
      onLog?.('Restored default app settings', 'ok');
    } catch (err) {
      onLog?.(`Restoring default app settings failed: ${String(err?.message || err)}`, 'err');
    } finally {
      // Show what the backend holds now, also after a partial failure (loadAll ends the loading state).
      await loadAll();
    }
  }, [client.settings, client.transferSettings, loadAll, onLog, onThemeModeChange]);

  if (loadError && !loading) {
    return (
      <div className="fs-settings-page">
        <SettingsHeader mode={mode} onModeChange={writeSettingsMode} searchQuery={searchQuery} onSearchChange={setSearchQuery} saveStatus="idle" onBack={onBack} />
        <div className="fs-settings-empty" role="alert">
          <p>The settings could not be read: {loadError}</p>
          <Button variant="chrome" onClick={loadAll}>Try again</Button>
        </div>
      </div>
    );
  }

  if (loading || !settings || !transferSettings) {
    return (
      <div className="fs-settings-page">
        <p className="fs-settings-empty" role="status">Loading settings...</p>
      </div>
    );
  }

  return (
    <div className="fs-settings-page">
      <SettingsHeader
        mode={mode}
        onModeChange={writeSettingsMode}
        searchQuery={searchQuery}
        onSearchChange={setSearchQuery}
        saveStatus={saveStatus}
        onBack={onBack}
      />

      <div className="fs-settings-body">
        {mode === 'simple' ? (
          <SimpleSettings
            settings={settings}
            transferSettings={transferSettings}
            themeMode={themeMode}
            onThemeModeChange={onThemeModeChange}
            onUpdateSetting={updateSetting}
            onUpdateTransferSetting={updateTransferSetting}
            prefs={prefs}
            onUpdatePref={updatePref}
            onApplyPreset={applyPreset}
            onShowAdvanced={() => writeSettingsMode('advanced')}
            onSaveNow={saveNow}
            searchQuery={searchQuery}
          />
        ) : (
          <AdvancedSettings
            client={client}
            settings={settings}
            transferSettings={transferSettings}
            themeMode={themeMode}
            onThemeModeChange={onThemeModeChange}
            onUpdateSetting={updateSetting}
            onUpdateTransferSetting={updateTransferSetting}
            prefs={prefs}
            onUpdatePref={updatePref}
            onApplyPreset={applyPreset}
            onClearPreviewCache={handleClearPreviewCache}
            cacheCleaning={cacheCleaning}
            onResetFactoryDefaults={handleResetFactoryDefaults}
            onSaveNow={saveNow}
            onSearchChange={setSearchQuery}
            searchQuery={searchQuery}
          />
        )}
      </div>
    </div>
  );
}

export default memo(SettingsPage);
