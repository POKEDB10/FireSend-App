import { useEffect, useRef, useState } from 'react';
import { PERFORMANCE_PRESETS } from './settingsSchema.js';
import { desktopClient } from '../../client/desktopClient.js';
import { Button } from '../../components/ui/Button.jsx';
import { Select } from '../../components/ui/Input.jsx';
import { useDialogs } from '../../dialogs/DialogProvider.jsx';
import { hydratePrefs } from '../../services/prefs.js';
import { runDesktopUpdateCheck } from '../../updates/desktopUpdater.js';
import { saveCustomThemesToStorage } from '../../theme/themeEngine.js';

/** The rows that are not one stored setting: { key, category, groupBox, label, help, words, htmlFor, control }. */
export function useSettingsActions({ transferSettings, onUpdateTransferSetting, onApplyPreset, onClearPreviewCache, onSaveNow, cacheCleaning = false }) {
  const dialogs = useDialogs();
  const backupInput = useRef(null);
  const [version, setVersion] = useState('');
  const [updatePhase, setUpdatePhase] = useState('idle');
  useEffect(() => {
    let shown = true;
    desktopClient.updater?.status().then((status) => { if (shown) setVersion(status.currentVersion); }).catch(() => {});
    return () => { shown = false; };
  }, []);
  const activePreset = PERFORMANCE_PRESETS.find(({ transfers }) => (
    transfers.maxParallelFiles === transferSettings?.maxParallelFiles && transfers.sessionPoolSize === transferSettings?.sessionPoolSize));

  const uploads = transferSettings?.uploadConflictPolicy || 'overwrite';
  const downloads = transferSettings?.downloadConflictPolicy || 'overwrite';

  const exportBackup = async () => {
    try {
      await onSaveNow?.(); // a change of the last moment belongs in it
      await desktopClient.backup.export();
    } catch (err) {
      dialogs.alert({ title: 'Export failed', message: String(err?.message || err) });
    }
  };

  const loadBackup = async (file) => {
    const failed = (err) => dialogs.alert({ title: 'The backup was not loaded', message: String(err?.message || err) });
    let payload;
    try {
      payload = JSON.parse(await file.text());
    } catch {
      payload = null;
    }
    if (!Array.isArray(payload?.profiles) || !payload.settings) {
      failed(`${file.name} is not a FireSend backup.`);
      return;
    }
    const confirmed = await dialogs.confirm({
      title: 'Load a backup',
      message: `Loads ${payload.profiles.length} connections, the themes, pinned folders and settings of ${file.name}. Connections that are in the backup go back to how they were saved, others stay. Settings are replaced.`,
      confirmLabel: 'Load',
      cancelLabel: 'Cancel',
    });
    if (!confirmed) return;
    let summary;
    try {
      await onSaveNow?.(); // or it would be stored over the loaded ones
      summary = await desktopClient.backup.import(payload, 'merge');
      // The page keeps its own copy of themes and pinned folders and would show the old ones.
      const saved = await desktopClient.settings.get();
      if (saved.customThemesJson) saveCustomThemesToStorage(JSON.parse(saved.customThemesJson));
      // A file must not write anything else into this window's storage.
      Object.entries(JSON.parse(saved.bookmarksJson || '{}'))
        .filter(([key, pins]) => /^firesend_(local_bookmarks$|remote_bookmarks_)/.test(key) && Array.isArray(pins))
        .forEach(([key, pins]) => window.localStorage.setItem(key, JSON.stringify(pins)));
      hydratePrefs({ uiPrefsJson: saved.uiPrefsJson || '{}' }); // an older backup has none: the defaults
    } catch (err) {
      failed(err);
      return;
    }
    const names = summary.profilesNeedingCredentials;
    const more = names.length > 10 ? ` and ${names.length - 10} more` : '';
    await dialogs.alert({
      title: 'Backup loaded',
      message: `${summary.profilesImported} connections loaded.${names.length ? ` Passwords are not in a backup. Enter them again for: ${names.slice(0, 10).join(', ')}${more}.` : ''}`,
    });
    window.location.reload();
  };

  const factoryReset = async () => {
    const confirmed = await dialogs.confirm({
      title: 'Factory reset',
      message: 'Deletes all connections and their saved passwords, server bookmarks, trusted host keys, the transfer queue and history, snapshots and auto-sync jobs, and restores default settings and appearance. This cannot be undone.',
      confirmLabel: 'Reset',
      cancelLabel: 'Cancel',
      tone: 'danger',
    });
    if (!confirmed) return;
    let warning = '';
    try {
      await desktopClient.backup.reset();
    } catch (err) {
      const message = String(err?.message || err);
      // The backend already wiped the data and only some saved passwords stayed: finish the reset and say so.
      if (!message.startsWith('Settings and connections were reset, but')) {
        dialogs.alert({ title: 'Factory reset failed', message });
        return;
      }
      warning = message;
    }
    try {
      // The backend reset does not touch this computer's stored themes, bookmarks and view settings.
      for (let i = window.localStorage.length - 1; i >= 0; i -= 1) {
        const key = window.localStorage.key(i);
        if (key && key.startsWith('firesend')) window.localStorage.removeItem(key);
      }
    } catch {
      // Storage unavailable: the reload still shows the reset data.
    }
    if (warning) await dialogs.alert({ title: 'Factory reset finished with a warning', message: warning });
    window.location.reload();
  };

  return [
    {
      key: 'preset',
      category: 'transfers',
      groupBox: 'Speed',
      words: 'preset performance balanced high concurrency low resource energy saver',
      label: 'Transfer speed',
      help: activePreset?.description ?? 'Your own numbers.',
      control: (
        <div className="fs-segments" role="group" aria-label="Transfer speed">
          {PERFORMANCE_PRESETS.map((preset) => (
            <Button key={preset.id} variant="chrome" active={activePreset === preset} aria-pressed={activePreset === preset} title={preset.description} onClick={() => onApplyPreset(preset)}>
              {preset.label}
            </Button>
          ))}
        </div>
      ),
    },
    {
      key: 'conflict', // Simple only; Advanced has one for each direction.
      words: 'conflict exists',
      label: 'If a file already exists',
      htmlFor: 'set-conflict',
      control: (
        <Select
          id="set-conflict"
          value={uploads === downloads ? uploads : ''}
          onChange={(e) => {
            onUpdateTransferSetting('uploadConflictPolicy', e.target.value);
            onUpdateTransferSetting('downloadConflictPolicy', e.target.value);
          }}
          variant="settings"
        >
          {uploads !== downloads && <option value="" disabled>Different for uploads and downloads</option>}
          <option value="overwrite">Replace it</option>
          <option value="rename">Keep both (rename the new file)</option>
          <option value="skip">Skip it</option>
        </Select>
      ),
    },
    {
      key: 'update',
      category: 'general',
      groupBox: 'Help, backup and clean-up',
      words: 'update upgrade new version',
      label: 'Version',
      help: version ? `This is FireSend ${version}.` : '',
      control: (
        <Button variant="chrome" disabled={updatePhase !== 'idle'}
          onClick={() => runDesktopUpdateCheck({ client: desktopClient, dialogs, silent: false, onPhaseChange: setUpdatePhase })}
        >
          {updatePhase === 'idle' ? 'Check for updates' : updatePhase}
        </Button>
      ),
    },
    {
      key: 'backup',
      category: 'general',
      groupBox: 'Help, backup and clean-up',
      words: 'export import restore configuration json',
      label: 'Backup',
      help: 'Connections, themes, pinned folders and settings in one file. Passwords are not in it.',
      control: (
        <>
          <Button onClick={exportBackup} variant="chrome">Save backup...</Button>
          <Button onClick={() => backupInput.current?.click()} variant="chrome">Load backup...</Button>
          <input
            ref={backupInput}
            type="file"
            accept=".json,application/json"
            aria-label="Backup file"
            hidden
            onChange={(event) => {
              const [file] = event.target.files;
              event.target.value = '';
              if (file) loadBackup(file);
            }}
          />
        </>
      ),
    },
    {
      key: 'tour',
      category: 'general',
      groupBox: 'Help, backup and clean-up',
      words: 'help',
      label: 'Tour',
      help: 'A short walk through the main window.',
      control: <Button variant="chrome" onClick={() => window.dispatchEvent(new CustomEvent('firesend:tour'))}>Show the tour</Button>,
    },
    {
      key: 'previews',
      category: 'general',
      groupBox: 'Help, backup and clean-up',
      words: 'cache temp sftp clear',
      label: 'Copies kept for previews',
      help: 'Server files you have looked at.',
      control: <Button onClick={onClearPreviewCache} disabled={cacheCleaning} variant="chrome">{cacheCleaning ? 'Deleting...' : 'Delete copies'}</Button>,
    },
    {
      key: 'reset',
      category: 'general',
      groupBox: 'Start over',
      words: 'factory reset maintenance',
      label: 'Delete everything',
      help: 'Factory reset: connections, saved passwords, pinned folders, trusted servers, transfers and settings.',
      control: <Button onClick={factoryReset} variant="chrome" className="fs-chrome-btn--danger">Factory reset...</Button>,
    },
  ];
}
