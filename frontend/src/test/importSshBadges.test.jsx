// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@testing-library/react';

const presets = vi.hoisted(() => ({}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => ({ presets }) }));
const { default: ImportSshConfigModal } = await import('../components/ImportSshConfigModal.jsx');

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

// Real shape: types/generated/SshConfigCandidate.ts (serde camelCase: alreadyExists, existsReason, proxyJump, identityFile).
const host = (alias, extra = {}) => ({ alias, hostName: `${alias}.example.test`, user: 'deploy', port: 22, identityFile: null, proxyJump: null, alreadyExists: false, existsReason: null, hasProxyJump: false, warnings: [], ...extra });

it('each scanned host shows its Already exists (with the reason), ProxyJump and Key badges', async () => {
  presets.sshConfigScan = vi.fn(async () => ({
    path: '~/.ssh/config',
    entries: [
      host('web', { alreadyExists: true, existsReason: 'Profile with this name already exists' }),
      host('db', { alreadyExists: true, proxyJump: 'bastion', hasProxyJump: true }),
      host('lab', { identityFile: '~/.ssh/lab_key' }),
    ],
    globalWarnings: [],
    totalFound: 3,
  }));
  render(<ImportSshConfigModal isOpen onClose={vi.fn()} />);
  const [web, db] = await screen.findAllByText('Already exists');
  expect(web.title).toBe('Profile with this name already exists');
  expect(db.title).toBe('Profile already exists in database');
  expect(screen.getByText('ProxyJump: bastion')).toBeTruthy();
  expect(screen.getByText('Key').title).toBe('IdentityFile: ~/.ssh/lab_key');
  expect(screen.getAllByText('Already exists')).toHaveLength(2);
});
