// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';
import KnownHostsSection from '../pages/settings/KnownHostsSection.jsx';
import { formatDateTime } from '../utils/displayFormat.js';

const host = 'sftp.example';
const key = {
  keyType: 'ssh-ed25519',
  fingerprint: 'b09d9ea9af99bd606e997d4881b1bc4ee977f72fab622344ec0b796feb5cf736',
  fingerprintSha256: 'SHA256:sJ2eqa+ZvWBumX1IgbG8Tul39y+rYiNE7At5b+tc9zY',
  firstTrustedAt: 1_700_000_000_000,
  lastSeenAt: 1_700_001_000_000,
};
const legacyHost = '[legacy.example]:2222';
const legacyKey = {
  keyType: null,
  fingerprint: '9ab2b82b6dcb301db88e9366ee2f0edb',
  fingerprintSha256: null,
  firstTrustedAt: null,
  lastSeenAt: null,
};

const mockKnownHosts = (hosts) => ({
  list: vi.fn().mockResolvedValue(hosts),
  remove: vi.fn().mockResolvedValue({ removed: true }),
});

afterEach(cleanup);

it('shows the trusted servers on the Connection page of the Advanced settings and lists hosts, key types, fingerprints and dates', async () => {
  const knownHosts = mockKnownHosts([
    { host, keys: [key, { ...key, keyType: 'ssh-rsa', fingerprint: 'rsa-hex', fingerprintSha256: 'SHA256:rsa' }] },
    { host: legacyHost, keys: [legacyKey] },
  ]);
  render(<AdvancedSettings client={{ knownHosts }} />);
  const nav = within(screen.getByRole('navigation', { name: 'Settings pages' }));
  expect(nav.getByText('AI assistants (MCP)')).toBeTruthy();
  fireEvent.click(nav.getByText('Connection'));

  expect(await screen.findByRole('heading', { name: host })).toBeTruthy();
  expect(screen.getByRole('heading', { name: legacyHost })).toBeTruthy();
  expect(screen.getByText(key.keyType)).toBeTruthy();
  expect(screen.getByText(key.fingerprintSha256)).toBeTruthy();
  expect(screen.getByText('ssh-rsa')).toBeTruthy();
  expect(screen.getByText('SHA256:rsa')).toBeTruthy();
  expect(screen.getByText('unknown type')).toBeTruthy();
  expect(screen.getByText(legacyKey.fingerprint)).toBeTruthy();
  expect(screen.getAllByText(`Trusted ${formatDateTime(key.firstTrustedAt)}, last seen ${formatDateTime(key.lastSeenAt)}`)).toHaveLength(2);
  expect(screen.getByText('Trusted -, last seen -')).toBeTruthy();
  expect(screen.getAllByRole('button', { name: 'Remove...' })).toHaveLength(3);
});

it('shows which key the server proved for a host with both confirmed and learned keys', async () => {
  const confirmedKey = { ...key, learned: false };
  const learnedKey = { ...key, keyType: 'ssh-rsa', fingerprint: 'rsa-hex', fingerprintSha256: 'SHA256:rsa', learned: true };
  const knownHosts = mockKnownHosts([{ host, keys: [confirmedKey, learnedKey] }]);
  render(<KnownHostsSection client={{ knownHosts }} />);

  const date = formatDateTime(key.firstTrustedAt);
  const confirmedRow = within((await screen.findByText(confirmedKey.keyType)).closest('.fs-settings-row'));
  expect(confirmedRow.getByText(`Trusted ${date}, last seen ${formatDateTime(key.lastSeenAt)}`)).toBeTruthy();
  expect(confirmedRow.queryByText(/Shown by the server itself/)).toBeNull();

  const learnedRow = within(screen.getByText(learnedKey.keyType).closest('.fs-settings-row'));
  expect(learnedRow.getByText(`Shown by the server itself ${date}, last seen ${formatDateTime(key.lastSeenAt)}`)).toBeTruthy();
  expect(learnedRow.queryByText(/Trusted on/)).toBeNull();
});

it('shows a key without a learned field as trusted', async () => {
  const knownHosts = mockKnownHosts([{ host: legacyHost, keys: [legacyKey] }]);
  render(<KnownHostsSection client={{ knownHosts }} />);

  const row = within((await screen.findByText(legacyKey.fingerprint)).closest('.fs-settings-row'));
  expect(row.getByText('Trusted -, last seen -')).toBeTruthy();
  expect(row.queryByText(/Shown by the server itself/)).toBeNull();
});

it('shows the empty state when there are no trusted keys', async () => {
  render(<KnownHostsSection client={{ knownHosts: mockKnownHosts([]) }} />);
  expect(await screen.findByText('No trusted server keys yet.')).toBeTruthy();
});

it.each([[host, key], [legacyHost, legacyKey]])('confirms the exact key for %s before removal', async (selectedHost, selectedKey) => {
  const knownHosts = mockKnownHosts([]);
  knownHosts.list.mockResolvedValueOnce([{ host: selectedHost, keys: [selectedKey] }]);
  render(<KnownHostsSection client={{ knownHosts }} />);

  fireEvent.click(await screen.findByRole('button', { name: 'Remove...' }));
  const confirmation = within(screen.getByRole('group', { name: 'Confirm key removal' }));
  expect(confirmation.getByText(`Remove ${selectedKey.keyType || 'unknown type'} key for ${selectedHost}? FireSend will ask you to check the key again the next time you connect.`)).toBeTruthy();
  const row = screen.getByRole('group', { name: 'Confirm key removal' }).closest('.fs-settings-row');
  expect(within(row).getByText(selectedKey.fingerprintSha256 || selectedKey.fingerprint)).toBeTruthy();

  fireEvent.click(confirmation.getByRole('button', { name: 'Keep' }));
  expect(screen.queryByRole('group', { name: 'Confirm key removal' })).toBeNull();
  expect(knownHosts.remove).not.toHaveBeenCalled();
  expect(knownHosts.list).toHaveBeenCalledTimes(1);

  fireEvent.click(screen.getByRole('button', { name: 'Remove...' }));
  fireEvent.click(screen.getByRole('button', { name: 'Remove' }));
  expect(await screen.findByText('No trusted server keys yet.')).toBeTruthy();
  expect(knownHosts.remove).toHaveBeenCalledExactlyOnceWith({
    host: selectedHost,
    keyType: selectedKey.keyType,
    fingerprint: selectedKey.fingerprint,
  });
  expect(knownHosts.list).toHaveBeenCalledTimes(2);
});

it('shows a rejected removal and reloads the list', async () => {
  const knownHosts = mockKnownHosts([{ host, keys: [key] }]);
  knownHosts.remove.mockRejectedValueOnce(new Error('The stored host key changed.'));
  render(<KnownHostsSection client={{ knownHosts }} />);

  fireEvent.click(await screen.findByRole('button', { name: 'Remove...' }));
  fireEvent.click(screen.getByRole('button', { name: 'Remove' }));
  expect((await screen.findByRole('alert')).textContent).toBe('The stored host key changed.');
  await waitFor(() => expect(knownHosts.list).toHaveBeenCalledTimes(2));
  expect(await screen.findByRole('button', { name: 'Remove...' })).toBeTruthy();
});

it('labels a trusted TLS certificate', async () => {
  const knownHosts = mockKnownHosts([{ host, keys: [{ ...key, keyType: 'tls-certificate' }] }]);
  render(<KnownHostsSection client={{ knownHosts }} />);
  expect(await screen.findByText('Certificate')).toBeTruthy();
});
