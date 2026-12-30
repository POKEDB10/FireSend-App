// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import FileBrowser from '../components/FileBrowser.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';

vi.mock('../client/appClient.js', () => ({ createAppClient: () => ({
  remote: { list: async (path) => ({ list: [], realPath: path }) },
}) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
afterEach(cleanup);

it('the remote address bar shows one root and navigates to the parent and root', async () => {
  const onNavigate = vi.fn();
  render(
    <QueryClientProvider client={new QueryClient()}>
      <DialogProvider>
        <FileBrowser sessionId="s1" profileId="p1" isConnected initialPath="/var//www" onNavigate={onNavigate} />
      </DialogProvider>
    </QueryClientProvider>,
  );
  await waitFor(() => expect(onNavigate).toHaveBeenCalledWith('/var//www'));
  expect(screen.getByTitle('Go to root').parentElement.textContent).toBe('/var/www');
  fireEvent.click(screen.getByRole('button', { name: 'www' }));
  await waitFor(() => expect(onNavigate).toHaveBeenLastCalledWith('/var/www'));
  fireEvent.click(screen.getByRole('button', { name: 'var' }));
  await waitFor(() => expect(onNavigate).toHaveBeenLastCalledWith('/var'));
  fireEvent.click(screen.getByRole('button', { name: '/' }));
  await waitFor(() => expect(onNavigate).toHaveBeenLastCalledWith('/'));
});

it('the remote address bar puts no separator between the root and the first folder', () => {
  const remote = readFileSync(join(SRC, 'components/FileBrowser.jsx'), 'utf8');
  expect(remote).toContain('{index > 0 ? <span className="fs-address-bar__sep">/</span> : null}');
});
