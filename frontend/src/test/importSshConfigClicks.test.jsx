// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';

const presets = vi.hoisted(() => ({}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => ({ presets }) }));
const { default: ImportSshConfigModal } = await import('../components/ImportSshConfigModal.jsx');

// Real shapes: types/generated/SshConfigScanResult.ts, SshConfigCandidate.ts, SshConfigImportReport.ts.
const host = (alias, extra = {}) => ({ alias, hostName: `${alias}.example.test`, user: 'deploy', port: 22, identityFile: null, proxyJump: null, alreadyExists: false, existsReason: null, hasProxyJump: false, warnings: [], ...extra });
const scan = {
  path: '~/.ssh/config',
  entries: [host('web'), host('db', { port: 2222, identityFile: '~/.ssh/db_key', proxyJump: 'bastion', hasProxyJump: true, warnings: ['ForwardAgent is ignored'] }), host('old', { alreadyExists: true })],
  globalWarnings: ['Include is not supported'],
  totalFound: 3,
};
const report = { importedCount: 2, skippedCount: 1, overwrittenCount: 0, importedProfileIds: ['p1', 'p2'], errors: [] };
beforeEach(() => {
  Object.assign(presets, { sshConfigScan: vi.fn(async () => scan), sshConfigImport: vi.fn(async () => report) });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

function setup() {
  const cb = { onClose: vi.fn(), onImportSuccess: vi.fn() };
  render(<ImportSshConfigModal isOpen {...cb} />);
  return cb;
}
const dialog = () => screen.getByRole('dialog');
const button = (name) => within(dialog()).getByRole('button', { name });
const ready = () => screen.findByText('Found 3 hosts in config');
const boxes = () => within(dialog()).getAllByRole('checkbox');

it('opening scans ~/.ssh/config and selects only the hosts that are new', async () => {
  setup();
  await ready();
  expect(presets.sshConfigScan).toHaveBeenCalledWith('~/.ssh/config');
  expect(boxes().map((b) => b.checked)).toEqual([true, true, false]);
  expect(button('Import 2 hosts').disabled).toBe(false);
});

it('a failed scan shows the error; a file without hosts says so and Import stays off', async () => {
  presets.sshConfigScan.mockRejectedValueOnce(new Error('File not found'));
  setup();
  expect((await screen.findByRole('alert')).textContent).toBe('Could not scan the file. Check the path and try again. File not found');
  presets.sshConfigScan.mockResolvedValueOnce({ path: 'x', entries: [], globalWarnings: [], totalFound: 0 });
  fireEvent.click(button('Scan file'));
  await screen.findByText('No hosts found. Check the file path and scan again.');
  expect(button('Import 0 hosts').disabled).toBe(true);
});

it('Select all, Deselect all and a row box change what Import counts', async () => {
  setup();
  await ready();
  fireEvent.click(button('Select all'));
  expect(button('Import 3 hosts')).toBeTruthy();
  fireEvent.click(button('Deselect all'));
  expect(button('Import 0 hosts').disabled).toBe(true);
  fireEvent.click(boxes()[1]);
  expect(boxes().map((b) => b.checked)).toEqual([false, true, false]);
  expect(button('Import 1 host')).toBeTruthy();
});

it('Import sends the selected hosts with Skip existing, shows the report and tells the app', async () => {
  const cb = setup();
  await ready();
  fireEvent.click(button('Import 2 hosts'));
  await screen.findByText(/Processed: 2 imported/);
  expect(presets.sshConfigImport).toHaveBeenCalledWith([
    { alias: 'web', hostName: 'web.example.test', user: 'deploy', port: 22, identityFile: null, proxyJump: null },
    { alias: 'db', hostName: 'db.example.test', user: 'deploy', port: 2222, identityFile: '~/.ssh/db_key', proxyJump: 'bastion' },
  ], 'skipExisting');
  expect(dialog().textContent).toContain('0 overwritten, 1 skipped.');
  expect(cb.onImportSuccess).toHaveBeenCalledTimes(1);
  // Nothing is left to cancel.
  expect(within(dialog()).queryByRole('button', { name: 'Cancel' })).toBeNull();
  fireEvent.click(button('Done'));
  expect(cb.onClose).toHaveBeenCalledTimes(1);
});

it('the Overwrite and Rename new strategies are sent as chosen', async () => {
  setup();
  await ready();
  fireEvent.click(screen.getByRole('radio', { name: 'Overwrite' }));
  fireEvent.click(button('Import 2 hosts'));
  await waitFor(() => expect(presets.sshConfigImport).toHaveBeenLastCalledWith(expect.any(Array), 'overwrite'));
  fireEvent.click(screen.getByRole('radio', { name: 'Rename new' }));
  fireEvent.click(button('Import 2 hosts'));
  await waitFor(() => expect(presets.sshConfigImport).toHaveBeenLastCalledWith(expect.any(Array), 'renameNew'));
});

it('a failed import shows the error and does not tell the app', async () => {
  presets.sshConfigImport.mockRejectedValueOnce(new Error('database is locked'));
  const cb = setup();
  await ready();
  fireEvent.click(button('Import 2 hosts'));
  const error = await screen.findByRole('alert');
  expect(error.textContent).toContain('database is locked');
  expect(cb.onImportSuccess).not.toHaveBeenCalled();
  expect(error.textContent).not.toContain('Could not scan the file');
});

it('the warnings list shows global and per-host warnings and can be hidden', async () => {
  setup();
  await ready();
  expect(button('Hide warnings (2)').getAttribute('aria-expanded')).toBe('true');
  expect(screen.getByText(/Include is not supported/)).toBeTruthy();
  expect(screen.getByText(/\[db\] ForwardAgent is ignored/)).toBeTruthy();
  fireEvent.click(button('Hide warnings (2)'));
  expect(screen.queryByText(/Include is not supported/)).toBeNull();
  fireEvent.click(button('Show warnings (2)'));
  expect(screen.getByText(/Include is not supported/)).toBeTruthy();
});

it('Cancel and a click on the backdrop close without importing', async () => {
  const cb = setup();
  await ready();
  fireEvent.click(button('Cancel'));
  fireEvent.click(dialog().parentElement);
  fireEvent.click(dialog());
  expect(cb.onClose).toHaveBeenCalledTimes(2);
  expect(presets.sshConfigImport).not.toHaveBeenCalled();
});

it('hosts that could not be imported are named, not reported as a success', async () => {
  presets.sshConfigImport.mockResolvedValueOnce({ ...report, importedCount: 1, errors: ["Failed to import 'db': database is locked"] });
  setup();
  await ready();
  fireEvent.click(button('Import 2 hosts'));
  expect((await screen.findByRole('alert')).textContent).toBe("Failed to import 'db': database is locked");
});
