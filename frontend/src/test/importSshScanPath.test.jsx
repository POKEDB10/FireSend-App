// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';

const presets = vi.hoisted(() => ({}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => ({ presets }) }));
const { default: ImportSshConfigModal } = await import('../components/ImportSshConfigModal.jsx');

// Real shape: types/generated/SshConfigScanResult.ts.
const scan = { path: '~/.ssh/config', entries: [{ alias: 'web', hostName: 'web.example.test', user: 'deploy', port: 22, identityFile: null, proxyJump: null, alreadyExists: false, existsReason: null, hasProxyJump: false, warnings: [] }], globalWarnings: [], totalFound: 1 };
beforeEach(() => { presets.sshConfigScan = vi.fn(async () => scan); });
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it('typing a path does not rescan; Scan file scans the typed path, or the default when the field is blank', async () => {
  render(<ImportSshConfigModal isOpen onClose={vi.fn()} />);
  await screen.findByText('Found 1 host in config');
  expect(presets.sshConfigScan).toHaveBeenCalledTimes(1);
  const path = screen.getByPlaceholderText('~/.ssh/config');
  fireEvent.change(path, { target: { value: ' /etc/ssh/ssh_config ' } });
  expect(presets.sshConfigScan).toHaveBeenCalledTimes(1);
  // The hosts of the other file are gone: importing them under this path would bring in the wrong ones.
  expect(screen.queryByText('Found 1 host in config')).toBeNull();
  expect(screen.getByRole('button', { name: 'Import 0 hosts' }).disabled).toBe(true);
  const scanButton = () => within(screen.getByRole('dialog')).getByRole('button', { name: 'Scan file' });
  fireEvent.click(scanButton());
  await waitFor(() => expect(presets.sshConfigScan).toHaveBeenLastCalledWith('/etc/ssh/ssh_config'));
  await within(screen.getByRole('dialog')).findByRole('button', { name: 'Scan file' });
  fireEvent.change(path, { target: { value: '   ' } });
  fireEvent.click(scanButton());
  await waitFor(() => expect(presets.sshConfigScan).toHaveBeenLastCalledWith(undefined));
  expect(presets.sshConfigScan).toHaveBeenCalledTimes(3);
});

it('opened again it reads the file that stands in the field', async () => {
  const { rerender } = render(<ImportSshConfigModal isOpen onClose={vi.fn()} />);
  await screen.findByText('Found 1 host in config');
  fireEvent.change(screen.getByPlaceholderText('~/.ssh/config'), { target: { value: '/work/ssh' } });
  rerender(<ImportSshConfigModal isOpen={false} onClose={vi.fn()} />);
  rerender(<ImportSshConfigModal isOpen onClose={vi.fn()} />);
  await screen.findByText('Found 1 host in config');
  expect(presets.sshConfigScan).toHaveBeenLastCalledWith('/work/ssh');
});
