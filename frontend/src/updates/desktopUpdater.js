import { formatSize } from '../utils/displayFormat.js';
import { listen } from '@tauri-apps/api/event';

let later = ''; // the version this window was told "Later" about

function buildUpdateMessage(update = {}) {
  const parts = [];
  if (update.version) {
    parts.push(`You have version ${update.currentVersion}.`);
  }
  if (update.notes) {
    parts.push('', update.notes.trim());
  } else {
    parts.push('', 'FireSend found a newer desktop build for this device.');
  }
  if (!update.installable) {
    parts.push('', 'The download page opens in your browser. Install it over this version: your servers and settings stay.');
    return parts.join('\n');
  }
  parts.push('', 'FireSend closes for the update and opens again. Running transfers stop; you can go on with them afterwards.');
  return parts.join('\n');
}

/** `onPhaseChange` gets the text to show, or 'idle'. */
export async function runDesktopUpdateCheck({
  client,
  dialogs,
  silent = true,
  onPhaseChange,
}) {
  const setPhase = (phase) => {
    if (typeof onPhaseChange === 'function') {
      onPhaseChange(phase);
    }
  };

  try {
    let status;
    try {
      status = await client.updater.status();
    } catch (error) {
      if (!silent) {
        await dialogs.alert({
          title: 'Updates are not available',
          message: error?.message || 'FireSend could not read the desktop updater configuration.',
          tone: 'danger',
        });
      }
      return { ok: false, configured: false };
    }

    if (!status.configured && !silent) {
      const store = status.source === 'Microsoft Store';
      await dialogs.alert({
        title: store ? 'The Microsoft Store updates FireSend' : 'This copy does not look for new versions',
        message: store ? 'New versions arrive by themselves. To get one now, open the Store, then Library, and look for updates.' : 'New versions are at https://firesend.pokedb.site/download',
      });
    }
    if (!status.configured || (silent && !status.checkOnStartup)) {
      return { ok: true, configured: false, skipped: true };
    }

    setPhase('Checking for updates...');
    let check;
    try {
      check = await client.updater.check();
    } catch (error) {
      if (!silent) {
        await dialogs.alert({
          title: 'Could not look for updates',
          message: error?.message || 'FireSend could not contact the update feed.',
          tone: 'danger',
        });
      } else {
        console.warn('Desktop updater check failed:', error?.message || 'Unknown updater error');
      }
      return { ok: false, configured: true };
    }

    if (!check.available) {
      if (!silent) {
        await dialogs.alert({
          title: 'FireSend is up to date',
          message: `FireSend ${check.currentVersion || ''}`.trim(),
        });
      }
      return { ok: true, configured: true, available: false };
    }

    setPhase('idle');
    if (silent && later === check.version) return { ok: true, configured: true, available: true, deferred: true };
    const confirmed = await dialogs.confirm({
      title: `FireSend ${check.version} is available`,
      message: buildUpdateMessage(check),
      confirmLabel: check.installable ? 'Install update' : 'Open the download page',
      cancelLabel: 'Later',
    });
    if (!confirmed) {
      later = check.version;
      return { ok: true, configured: true, available: true, deferred: true };
    }

    if (!check.installable) {
      later = check.version;
      try {
        await client.updater.openPage();
      } catch (error) {
        await dialogs.alert({
          title: 'Could not open the browser',
          message: `${error?.message || error} The new version is at https://firesend.pokedb.site/download`,
          tone: 'danger',
        });
      }
      return { ok: true, configured: true, available: true };
    }

    setPhase('Installing update...');
    let install;
    let shown = '';
    const unlisten = await listen('desktop:update-progress', ({ payload }) => {
      const { downloaded = 0, contentLength } = payload ?? {};
      const text = contentLength
        ? `Downloading update... ${Math.min(100, Math.floor((downloaded / contentLength) * 100))} %`
        : `Downloading update... ${formatSize(downloaded)}`;
      if (text !== shown) setPhase(downloaded === contentLength ? 'Installing update...' : text);
      shown = text;
    }).catch(() => () => {});
    try {
      install = await client.updater.install();
    } catch (error) {
      setPhase('idle');
      await dialogs.alert({
        title: 'Update failed',
        message: error?.message || 'FireSend could not install the update.',
        tone: 'danger',
      });
      return { ok: false, configured: true, available: true };
    } finally {
      unlisten();
    }

    if (!install.installed) {
      if (!silent) {
        await dialogs.alert({
          title: 'No update to install',
          message: 'The update was already applied or no newer build is available.',
        });
      }
      return { ok: true, configured: true, available: false };
    }

    if (!install.willExit) {
      await dialogs.alert({
        title: 'Update installed',
        message: 'FireSend will restart to finish applying the new build.',
      });
    }
    return { ok: true, configured: true, available: true, installed: true };
  } finally {
    setPhase('idle');
  }
}
