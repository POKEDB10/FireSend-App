import { expect, it, vi } from 'vitest';

const events = vi.hoisted(() => ({ handler: null, unlisten: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name, handler) => {
    if (name === 'desktop:update-progress') events.handler = handler;
    return events.unlisten;
  }),
}));
const { runDesktopUpdateCheck } = await import('../updates/desktopUpdater.js');

// The app sent the progress of the download and nobody listened: a large update looked like it was stuck.
it('an update shows how much of it is downloaded, and stops listening at the end', async () => {
  const phases = [];
  const send = (downloaded, contentLength = 200) => events.handler({ payload: { downloaded, contentLength } });
  const client = {
    updater: {
      status: async () => ({ configured: true, checkOnStartup: true }),
      check: async () => ({ available: true, installable: true, version: '9.9.9' }),
      install: async () => {
        [20, 21, 100, 200].forEach((bytes) => send(bytes));
        send(3 * 1048576, null);
        throw new Error('bad signature');
      },
    },
  };
  const dialogs = { confirm: async () => true, alert: vi.fn(async () => {}) };
  const result = await runDesktopUpdateCheck({ client, dialogs, onPhaseChange: (phase) => phases.push(phase) });
  expect(phases).toEqual([
    'Checking for updates...', 'idle', 'Installing update...', 'Downloading update... 10 %', 'Downloading update... 50 %',
    'Installing update...', 'Downloading update... 3.1 MB', 'idle', 'idle',
  ]);
  expect(dialogs.alert.mock.calls[0][0].message).toBe('bad signature');
  expect(result.ok).toBe(false);
  expect(events.unlisten).toHaveBeenCalledTimes(1);
});

it('a version without a signature leads to the download page, and Later holds until the next version', async () => {
  let version = '9.9.8';
  const updater = {
    status: async () => ({ configured: true, checkOnStartup: true }),
    check: async () => ({ available: true, installable: false, currentVersion: '0.3.15', version, notes: 'Faster' }),
    install: vi.fn(),
    openPage: vi.fn(async () => {}),
  };
  const dialogs = { confirm: vi.fn(async () => false), alert: vi.fn(async () => {}) };
  const run = (silent) => runDesktopUpdateCheck({ client: { updater }, dialogs, silent });
  await run(true);
  await run(true);
  expect(dialogs.confirm).toHaveBeenCalledTimes(1);
  expect(dialogs.confirm.mock.calls[0][0]).toMatchObject({ title: 'FireSend 9.9.8 is available', confirmLabel: 'Open the download page' });
  expect(dialogs.confirm.mock.calls[0][0].message).toContain('You have version 0.3.15.');
  await run(false);
  expect(dialogs.confirm).toHaveBeenCalledTimes(2);
  version = '9.9.9';
  dialogs.confirm.mockResolvedValue(true);
  await run(true);
  expect(updater.openPage).toHaveBeenCalledTimes(1);
  expect(updater.install).not.toHaveBeenCalled();
});

// Pressing "Check for updates" in a copy that has no updates of its own did nothing at all.
it('the Store version says where its updates come from, and only when asked', async () => {
  const dialogs = { alert: vi.fn(async () => {}) };
  const updater = { status: async () => ({ configured: false, source: 'Microsoft Store' }), check: vi.fn() };
  await runDesktopUpdateCheck({ client: { updater }, dialogs, silent: true });
  expect(dialogs.alert).not.toHaveBeenCalled();
  await runDesktopUpdateCheck({ client: { updater }, dialogs, silent: false });
  expect(dialogs.alert.mock.calls[0][0].title).toBe('The Microsoft Store updates FireSend');
  updater.status = async () => ({ configured: false, source: null });
  await runDesktopUpdateCheck({ client: { updater }, dialogs, silent: false });
  expect(dialogs.alert.mock.calls[1][0].message).toContain('firesend.pokedb.site/download');
  expect(updater.check).not.toHaveBeenCalled();
});
