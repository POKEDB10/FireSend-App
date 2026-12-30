// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import FileBrowser from '../components/FileBrowser.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';

const client = vi.hoisted(() => ({ local: {}, remote: { list: vi.fn() }, native: {}, transfer: {} }));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onDragDropEvent: async () => () => {} }) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
vi.mock('@tanstack/react-virtual', () => ({
  useVirtualizer: ({ count }) => ({
    getVirtualItems: () => Array.from({ length: count }, (_, index) => ({ index, key: index, start: index * 28, size: 28 })),
    getTotalSize: () => count * 28, scrollToIndex: () => {}, measureElement: () => {}, measure: () => {},
  }),
}));

afterEach(cleanup);

it('each checkbox of the server list says what it selects', async () => {
  client.remote.list.mockResolvedValue({ realPath: '/srv', list: [{ name: 'a.txt', type: 'f', size: 1 }] });
  render(
    <QueryClientProvider client={new QueryClient()}><DialogProvider>
      <FileBrowser sessionId="s1" profileId="p1" isConnected initialPath="/srv" />
    </DialogProvider></QueryClientProvider>,
  );
  expect(await screen.findByRole('checkbox', { name: 'Select a.txt' })).toBeTruthy();
  expect(screen.getByRole('checkbox', { name: 'Select all server files' })).toBeTruthy();
});

it('a number setting nobody changed shows the value that is used', () => {
  render(<AdvancedSettings settings={{}} transferSettings={{ maxRetryDelaySecs: null }} searchQuery="Longest retry delay" />);
  expect(screen.getByLabelText('Longest retry delay').value).toBe('30');
});
