// @vitest-environment jsdom
import { act, cleanup, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import LocalPane from '../components/shell/LocalPane.jsx';
import RemotePane from '../components/shell/RemotePane.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { LayoutProvider } from '../stores/layoutStore.jsx';

vi.mock('../components/LocalBrowser.jsx', () => ({ default: () => 'local files' }));
vi.mock('../components/FileBrowser.jsx', () => ({ default: () => 'server files' }));
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it('a low window has no folder trees and does not read folders for them; they come back with the height', async () => {
  const query = { matches: true, addEventListener: (_, fn) => query.listeners.push(fn), removeEventListener: () => {}, listeners: [] };
  vi.stubGlobal('matchMedia', () => query);
  const list = vi.fn(async () => ({ list: [] }));
  render(
    <DialogProvider><LayoutProvider onPersist={() => {}}>
      <LocalPane client={{ local: { list } }} localPath="C:\\a" localRootPath="C:\\" onPersistLayout={() => {}} />
      <RemotePane client={{ remote: { list } }} creds={{ sessionId: 's1' }} remotePath="/srv" onPersistLayout={() => {}} />
    </LayoutProvider></DialogProvider>,
  );
  await act(async () => {});
  expect(screen.getByText(/local files/)).toBeTruthy();
  expect(list).not.toHaveBeenCalled();
  expect(screen.queryByRole('separator')).toBeNull();
  query.matches = false;
  await act(async () => query.listeners.forEach((fn) => fn()));
  expect(list).toHaveBeenCalled();
  expect(screen.getAllByRole('separator')).toHaveLength(2);
});
