// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { AppClientError, createDesktopClient } from '../client/desktopClient.js';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { askBeforeReplacing, leftOutText } from '../utils/archiveReplace.js';
import { mockInvoke } from './setup.js';

const client = vi.hoisted(() => ({ viewer: {}, native: {}, archive: {} }));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('../services/activityLogger.js', () => ({ activityLogger: { log: vi.fn() } }));
vi.mock('../components/Editor.jsx', () => ({ default: () => null }));
const { default: UniversalViewer } = await import('../viewers/UniversalViewer.jsx');

const exists = () => new AppClientError('Already there: a.txt', { code: 'ARCHIVE_TARGET_EXISTS' });
beforeEach(() => {
  client.viewer.open = vi.fn(async (source, path) => ({ source, path, name: path.split('/').pop(), extension: 'zip', mime: 'application/zip', viewerKind: 'archive', size: 10, large: false, binary: true }));
  client.archive.open = vi.fn(async () => ({ entries: [{ name: 'a.txt', path: 'a.txt', parent: '', entryType: 'file', size: 1 }] }));
  client.archive.extract = vi.fn();
});
afterEach(() => { cleanup(); vi.clearAllMocks(); });

it('asks before files are replaced, and sends the call again only on yes', async () => {
  const run = vi.fn(async (overwrite) => { if (!overwrite) throw exists(); return { extracted: 1 }; });
  const confirm = vi.fn(async () => true);
  expect(await askBeforeReplacing({ confirm }, run)).toEqual({ extracted: 1 });
  expect(run.mock.calls).toEqual([[false], [true]]);
  expect(confirm.mock.calls[0][0]).toMatchObject({ title: 'Replace existing files?', message: 'Already there: a.txt' });

  run.mockClear();
  expect(await askBeforeReplacing({ confirm: async () => false }, run)).toBeNull();
  expect(run.mock.calls).toEqual([[false]]);
});

it('another error is passed on without a question', async () => {
  const confirm = vi.fn();
  await expect(askBeforeReplacing({ confirm }, async () => { throw new Error('Disk full'); })).rejects.toThrow('Disk full');
  expect(confirm).not.toHaveBeenCalled();
});

it('names the first five things that were left out', () => {
  expect(leftOutText([])).toBe('');
  expect(leftOutText(['a: link'])).toBe('Left out 1 item(s): a: link');
  expect(leftOutText(['1', '2', '3', '4', '5', '6', '7'])).toBe('Left out 7 item(s): 1; 2; 3; 4; 5 and 2 more');
});

it('overwrite is sent only when it is true', async () => {
  mockInvoke.mockReset();
  mockInvoke.mockResolvedValue({ ok: true, data: { skipped: [] } });
  const { archive } = createDesktopClient();
  await archive.extract({ path: '/a.zip', destination: '/', overwrite: false });
  await archive.create({ archivePath: '/a.zip' });
  await archive.extract({ path: '/a.zip', destination: '/', overwrite: true });
  await archive.create({ archivePath: '/a.zip', overwrite: true });
  expect(mockInvoke.mock.calls.map(([, { input }]) => input.overwrite)).toEqual([undefined, undefined, true, true]);
  expect('overwrite' in mockInvoke.mock.calls[0][1].input).toBe(false);
});

const openArchive = async (path = '/srv/a.zip') => {
  const page = (at) => <DialogProvider><UniversalViewer tabId="t" active file={{ source: 'remote', profileId: 'p1', server: 'me@host:22', remotePath: at, name: at.split('/').pop() }} /></DialogProvider>;
  const view = render(page(path));
  await screen.findByRole('button', { name: 'Extract all' });
  return (at) => view.rerender(page(at));
};
const extractAll = () => fireEvent.click(screen.getByRole('button', { name: 'Extract all' }));

it('Extract all is off while it runs and then says what it did', async () => {
  let answer;
  client.archive.extract.mockImplementation(() => new Promise((resolve) => { answer = resolve; }));
  await openArchive();
  extractAll();
  expect(screen.getByRole('button', { name: 'Extract all' }).disabled).toBe(true);
  await act(async () => answer({ extracted: 3, skipped: ['x: link'] }));
  expect((await screen.findByText('Extracted 3 file(s), left out 1')).title).toBe('Left out 1 item(s): x: link');
  client.archive.extract.mockRejectedValueOnce(new Error('No space left'));
  extractAll();
  expect((await screen.findByRole('alert')).textContent).toBe('No space left');
});

it('Extract all asks before it replaces; no changes nothing', async () => {
  client.archive.extract.mockImplementation(async ({ overwrite }) => { if (!overwrite) throw exists(); return { extracted: 1, skipped: [] }; });
  await openArchive();
  extractAll();
  fireEvent.click(await screen.findByRole('button', { name: 'Cancel' }));
  await screen.findByText('Nothing was changed.');
  expect(client.archive.extract).toHaveBeenCalledTimes(1);
  extractAll();
  fireEvent.click(await screen.findByRole('button', { name: 'Replace' }));
  await screen.findByText('Extracted 1 file(s)');
});

it('an answer for the archive shown before is not shown for the next one', async () => {
  let answer;
  client.archive.extract.mockImplementation(() => new Promise((resolve) => { answer = resolve; }));
  const show = await openArchive();
  extractAll();
  show('/srv/b.zip');
  await waitFor(() => expect(client.archive.open).toHaveBeenCalledWith('remote', '/srv/b.zip', 'p1|me@host:22'));
  await act(async () => answer({ extracted: 3, skipped: [] }));
  await screen.findByRole('button', { name: 'Extract all' });
  expect(screen.queryByText(/^Extracted/)).toBeNull();
});

it('a double-click on an entry reads it once, and a late answer does not take the place of a newer one', async () => {
  const entry = (name) => ({ name, path: name, parent: '', entryType: 'file', size: 1 });
  client.archive.open.mockResolvedValue({ entries: [entry('a.txt'), entry('b.txt')] });
  const answers = {};
  client.archive.readEntry = vi.fn(({ entryPath }) => new Promise((done) => { answers[entryPath] = () => done({ bytes: [...new TextEncoder().encode(`text of ${entryPath}`)], truncated: false }); }));
  render(<DialogProvider><UniversalViewer tabId="t" active file={{ source: 'local', localPath: '/x/a.zip', name: 'a.zip' }} /></DialogProvider>);
  const first = await screen.findByRole('button', { name: /a\.txt/ });
  fireEvent.click(first);
  fireEvent.click(first);
  fireEvent.doubleClick(first);
  expect(client.archive.readEntry).toHaveBeenCalledTimes(1);
  fireEvent.click(screen.getByRole('button', { name: /b\.txt/ }));
  await act(async () => answers['b.txt']());
  await act(async () => answers['a.txt']());
  expect(screen.getByText('text of b.txt')).toBeTruthy();
});
