// @vitest-environment jsdom
import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
import { invoke } from '@tauri-apps/api/core';
import McpAccessSection from '../pages/settings/McpAccessSection.jsx';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';
import { resetPlatformCacheForTests } from '../hooks/usePlatform.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const ok = (data) => ({ ok: true, data, error: null, code: null });
// Real shapes: commands.rs McpBridgeStatusResponse and mcp/security.rs ProfileMcpPolicy (camelCase), via direct invoke.
const STATUS = { activeClients: 1, endpoint: '\\\\.\\pipe\\firesend-mcp', totalTools: 28, totalToolCalls: 5, enabled: true };
const POLICY = { accessMode: 'read_write_no_delete', allowedLocalRoot: 'C:\\keep' };

beforeEach(() => {
  invoke.mockReset();
  invoke.mockImplementation(async (cmd) => {
    if (cmd === 'mcp_get_bridge_status') return ok(STATUS);
    if (cmd === 'profiles_list') return ok([{ id: 'p1', name: 'Web', host: 'web.example', port: 22 }]);
    if (cmd === 'mcp_get_profile_policy') return ok(POLICY);
    if (cmd === 'mcp_set_profile_policy') return ok(true);
    // Real shape: mcp/security.rs McpGlobalPolicy (camelCase).
    if (cmd === 'mcp_get_global_policy') return ok({ allowedLocalRoot: 'C:\\ai' });
    if (cmd === 'mcp_set_global_policy') return ok(true);
    throw new Error(`unexpected ${cmd}`);
  });
});
afterEach(() => {
  cleanup();
  resetPlatformCacheForTests();
});

it('shows the live server status and copies the pipe address', async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
  render(<McpAccessSection />);
  expect(await screen.findByText('Running. 1 assistant connected, 5 tool calls so far.')).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Copy' }));
  expect(writeText).toHaveBeenCalledWith(STATUS.endpoint);
  expect(await screen.findByRole('button', { name: 'Copied' })).toBeTruthy();
});

it('says Not running when the status call fails', async () => {
  invoke.mockImplementation(async (cmd) => {
    if (cmd === 'mcp_get_bridge_status') throw new Error('no bridge');
    return ok([]);
  });
  render(<McpAccessSection />);
  expect(await screen.findByText('Not running.')).toBeTruthy();
  expect(screen.getByText(/Save a connection first/)).toBeTruthy();
});

it('saves the access for a connection and keeps the stored local limit', async () => {
  render(<McpAccessSection />);
  await waitFor(() => expect(invoke).toHaveBeenCalledWith('mcp_get_profile_policy', { profileId: 'p1' }));
  const access = screen.getByLabelText('Access');
  await waitFor(() => expect(access.disabled).toBe(false));
  fireEvent.change(access, { target: { value: 'read_only' } });
  expect(screen.getByText(/Changes and transfers are blocked/)).toBeTruthy();
  fireEvent.change(screen.getByLabelText('Only inside this server folder'), { target: { value: '  /srv  ' } });
  fireEvent.click(screen.getByRole('button', { name: 'Save access' }));
  expect(await screen.findByText('Saved.')).toBeTruthy();
  expect(invoke).toHaveBeenCalledWith('mcp_set_profile_policy', {
    profileId: 'p1',
    policy: { accessMode: 'read_only', allowedRemoteRoot: '/srv', allowedLocalRoot: 'C:\\keep' },
  });
});

it('limits assistants to a local folder: the field saves trimmed, and empty saves no limit', async () => {
  render(<McpAccessSection />);
  const local = await screen.findByLabelText('Only inside this local folder');
  await waitFor(() => expect(local.disabled).toBe(false));
  expect(local.value).toBe('C:\\keep');
  expect(screen.getByText(/For uploads, downloads and sync previews of this connection, links included/).textContent).toContain('The folder for all assistants above counts too.');
  fireEvent.change(local, { target: { value: '  D:\\work  ' } });
  fireEvent.click(screen.getByRole('button', { name: 'Save access' }));
  await waitFor(() => expect(invoke).toHaveBeenCalledWith('mcp_set_profile_policy', {
    profileId: 'p1',
    policy: { accessMode: 'read_write_no_delete', allowedRemoteRoot: null, allowedLocalRoot: 'D:\\work' },
  }));
  fireEvent.change(local, { target: { value: '   ' } });
  fireEvent.click(screen.getByRole('button', { name: 'Save access' }));
  await waitFor(() => expect(invoke).toHaveBeenCalledWith('mcp_set_profile_policy', {
    profileId: 'p1',
    policy: { accessMode: 'read_write_no_delete', allowedRemoteRoot: null, allowedLocalRoot: null },
  }));
});

it('limits every local file tool to one app-wide folder: loads it, saves trimmed, empty removes it, errors show', async () => {
  render(<McpAccessSection />);
  const appRoot = await screen.findByLabelText('Only inside this folder');
  await waitFor(() => expect(appRoot.disabled).toBe(false));
  expect(appRoot.value).toBe('C:\\ai');
  fireEvent.change(appRoot, { target: { value: '  D:\\ai-work  ' } });
  fireEvent.click(screen.getByRole('button', { name: 'Save folder limit' }));
  expect(await screen.findByText('Folder limit saved.')).toBeTruthy();
  expect(invoke).toHaveBeenCalledWith('mcp_set_global_policy', { policy: { allowedLocalRoot: 'D:\\ai-work', allowLocalDelete: false, readOnly: false } });
  expect(appRoot.value).toBe('D:\\ai-work');
  fireEvent.change(appRoot, { target: { value: '   ' } });
  fireEvent.click(screen.getByRole('button', { name: 'Save folder limit' }));
  expect(await screen.findByText('Folder limit removed.')).toBeTruthy();
  expect(invoke).toHaveBeenCalledWith('mcp_set_global_policy', { policy: { allowedLocalRoot: null, allowLocalDelete: false, readOnly: false } });
  // Real refusal text: mcp/security.rs checked_global_local_root.
  invoke.mockImplementation(async (cmd) => (cmd === 'mcp_set_global_policy' ? { ok: false, data: null, error: 'Folder not found: E:\\gone', code: null } : ok([])));
  fireEvent.change(appRoot, { target: { value: 'E:\\gone' } });
  fireEvent.click(screen.getByRole('button', { name: 'Save folder limit' }));
  expect(await screen.findByText('Folder not found: E:\\gone')).toBeTruthy();
});

it('one choice for all servers: read and write by default, read only saves at once and keeps the other limits', async () => {
  render(<McpAccessSection />);
  const all = await screen.findByLabelText('On all servers');
  await waitFor(() => expect(all.disabled).toBe(false));
  expect(all.value).toBe('write');
  fireEvent.change(all, { target: { value: 'read' } });
  await waitFor(() => expect(all.value).toBe('read'));
  expect(invoke).toHaveBeenCalledWith('mcp_set_global_policy', { policy: { allowedLocalRoot: 'C:\\ai', allowLocalDelete: false, readOnly: true } });
  expect(screen.getByText(/Assistants can only list and read/)).toBeTruthy();
  // The other switch must not turn it off again.
  fireEvent.click(screen.getByLabelText('Allow moving local files to the Recycle Bin'));
  await waitFor(() => expect(invoke).toHaveBeenCalledWith('mcp_set_global_policy', { policy: { allowedLocalRoot: 'C:\\ai', allowLocalDelete: true, readOnly: true } }));
  invoke.mockImplementation(async (cmd) => (cmd === 'mcp_set_global_policy' ? { ok: false, data: null, error: 'database is locked', code: null } : ok([])));
  fireEvent.change(all, { target: { value: 'write' } });
  expect(await screen.findByText('database is locked')).toBeTruthy();
  expect(all.value).toBe('read');
});

it('Recycle Bin switch: off by default, saves at once with the saved folder, keeps it when folders are saved, errors show', async () => {
  render(<McpAccessSection />);
  const sw = await screen.findByLabelText('Allow moving local files to the Recycle Bin');
  await waitFor(() => expect(sw.disabled).toBe(false));
  expect(sw.checked).toBe(false);
  // An unsaved edit in the folder field is not sent by the switch.
  fireEvent.change(screen.getByLabelText('Only inside this folder'), { target: { value: 'D:\\draft' } });
  fireEvent.click(sw);
  expect(await screen.findByText('Recycle Bin moves allowed.')).toBeTruthy();
  expect(invoke).toHaveBeenCalledWith('mcp_set_global_policy', { policy: { allowedLocalRoot: 'C:\\ai', allowLocalDelete: true, readOnly: false } });
  expect(sw.checked).toBe(true);
  fireEvent.click(screen.getByRole('button', { name: 'Save folder limit' }));
  expect(await screen.findByText('Folder limit saved.')).toBeTruthy();
  expect(invoke).toHaveBeenCalledWith('mcp_set_global_policy', { policy: { allowedLocalRoot: 'D:\\draft', allowLocalDelete: true, readOnly: false } });
  fireEvent.click(sw);
  expect(await screen.findByText('Recycle Bin moves turned off.')).toBeTruthy();
  expect(invoke).toHaveBeenCalledWith('mcp_set_global_policy', { policy: { allowedLocalRoot: 'D:\\draft', allowLocalDelete: false, readOnly: false } });
  invoke.mockImplementation(async (cmd) => (cmd === 'mcp_set_global_policy' ? { ok: false, data: null, error: 'database is locked', code: null } : ok([])));
  fireEvent.click(sw);
  expect(await screen.findByText('database is locked')).toBeTruthy();
  expect(sw.checked).toBe(false);
});

it('uses Trash wording for the local delete switch on Linux', async () => {
  const client = { system: { platform: vi.fn().mockResolvedValue('linux') } };
  render(<McpAccessSection client={client} />);
  const sw = await screen.findByRole('checkbox', { name: 'Allow moving local files to the Trash' });
  await waitFor(() => expect(sw.disabled).toBe(false));
  fireEvent.click(sw);
  expect(await screen.findByText('Trash moves allowed.')).toBeTruthy();
});

it('blocks each app-wide policy control while the other saves', async () => {
  const deleteSave = Promise.withResolvers();
  const folderSave = Promise.withResolvers();
  const savePolicy = vi.fn().mockReturnValueOnce(deleteSave.promise).mockReturnValueOnce(folderSave.promise);
  invoke.mockImplementation(async (cmd, args) => {
    if (cmd === 'mcp_get_global_policy') return ok({ allowedLocalRoot: 'C:\\ai', allowLocalDelete: true });
    if (cmd === 'mcp_set_global_policy') return savePolicy(args);
    return ok([]);
  });
  render(<McpAccessSection />);
  const sw = screen.getByLabelText('Allow moving local files to the Recycle Bin');
  const saveFolder = screen.getByRole('button', { name: 'Save folder limit' });
  await waitFor(() => expect(sw.checked).toBe(true));
  fireEvent.change(screen.getByLabelText('Only inside this folder'), { target: { value: 'D:\\draft' } });

  fireEvent.click(sw);
  expect(saveFolder.disabled).toBe(true);
  saveFolder.click();
  expect(savePolicy).toHaveBeenCalledTimes(1);
  deleteSave.resolve(ok(true));
  expect(await screen.findByText('Recycle Bin moves turned off.')).toBeTruthy();

  expect(saveFolder.disabled).toBe(false);
  fireEvent.click(saveFolder);
  expect(savePolicy).toHaveBeenLastCalledWith({ policy: { allowedLocalRoot: 'D:\\draft', allowLocalDelete: false, readOnly: false } });
  expect(sw.disabled).toBe(true);
  sw.click();
  expect(savePolicy).toHaveBeenCalledTimes(2);
  folderSave.resolve(ok(true));
  expect(await screen.findByText('Folder limit saved.')).toBeTruthy();
  expect(sw.disabled).toBe(false);
});

it('Recycle Bin switch shows a saved On', async () => {
  invoke.mockImplementation(async (cmd) => (cmd === 'mcp_get_global_policy' ? ok({ allowedLocalRoot: null, allowLocalDelete: true }) : ok([])));
  render(<McpAccessSection />);
  const sw = await screen.findByLabelText('Allow moving local files to the Recycle Bin');
  await waitFor(() => expect(sw.checked).toBe(true));
});

it('sets up one AI app per click and says where FireSend was added, or why a file was left alone', async () => {
  invoke.mockImplementation(async (cmd, args) => {
    if (cmd === 'mcp_get_bridge_status') return ok(STATUS);
    if (cmd === 'profiles_list') return ok([]);
    // Real shapes: mcp/mod.rs install_mcp_into_clients reply, and its refusal of a file that is not plain JSON.
    if (cmd === 'mcp_install_client_config' && args.target === 'claude') {
      return ok({ status: 'success', binary_registered: 'C:\\FireSend\\firesend.exe', config_paths: ['C:\\Users\\me\\AppData\\Roaming\\Claude\\claude_desktop_config.json'] });
    }
    if (cmd === 'mcp_install_client_config') {
      return { ok: false, data: null, error: 'C:\\Users\\me\\AppData\\Roaming\\Code\\User\\mcp.json is not plain JSON (expected value at line 1 column 1), so it was left unchanged. Add the firesend server to it by hand.', code: null };
    }
    throw new Error(`unexpected ${cmd}`);
  });
  render(<McpAccessSection />);
  fireEvent.click(await screen.findByRole('button', { name: 'Claude Desktop' }));
  expect(await screen.findByText('Added FireSend to C:\\Users\\me\\AppData\\Roaming\\Claude\\claude_desktop_config.json. Restart Claude Desktop to use it.')).toBeTruthy();
  expect(invoke).toHaveBeenCalledWith('mcp_install_client_config', { target: 'claude' });
  fireEvent.click(screen.getByRole('button', { name: 'VS Code' }));
  expect(await screen.findByText(/mcp\.json is not plain JSON .*so it was left unchanged/)).toBeTruthy();
  expect(invoke).toHaveBeenCalledWith('mcp_install_client_config', { target: 'vscode' });
  expect(invoke.mock.calls.some(([cmd, a]) => cmd === 'mcp_install_client_config' && a.target === 'all')).toBe(false);
});

it('Advanced settings has an AI Assistants page that renders the section', async () => {
  render(<AdvancedSettings settings={{}} transferSettings={{}} onUpdateSetting={vi.fn()} onUpdateTransferSetting={vi.fn()} />);
  fireEvent.click(screen.getByText('AI assistants (MCP)'));
  expect(await screen.findByText('MCP server')).toBeTruthy();
  expect(screen.queryByText(/No setting matches/)).toBeNull();
  expect(existsSync(join(SRC, 'components/settings/McpSettingsPanel.jsx'))).toBe(false);
});

it('Save keeps its own width instead of stretching across the box', async () => {
  render(<McpAccessSection />);
  await screen.findByLabelText('Access');
  const save = screen.getByRole('button', { name: 'Save access' });
  expect(save.matches('.fs-settings-row > :last-child > .fs-chrome-btn')).toBe(true);
  const css = readFileSync(join(SRC, 'index.css'), 'utf8');
  expect(css).toMatch(/\.fs-settings-row > :last-child\s*\{[^}]*display: flex;[^}]*justify-content: flex-end;/);
  expect(save.style.width).toBe('');
});

it('"Saved." goes away as soon as the access on screen is another one', async () => {
  render(<McpAccessSection />);
  const access = await screen.findByLabelText('Access');
  await waitFor(() => expect(access.disabled).toBe(false));
  fireEvent.click(screen.getByRole('button', { name: 'Save access' }));
  expect(await screen.findByText('Saved.')).toBeTruthy();
  fireEvent.change(access, { target: { value: 'disabled' } });
  expect(screen.queryByText('Saved.')).toBeNull();
});
