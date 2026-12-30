// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import DirectoryTree from '../components/DirectoryTree.jsx';
import { dragDropStore } from '../stores/dragDropStore.js';

afterEach(() => { cleanup(); vi.restoreAllMocks(); dragDropStore.clearDragImmediately(); });

const dir = (path) => ({ type: 'dir', path, name: path.split('/').pop(), isHidden: false });
const names = () => [...document.querySelectorAll('.fs-directory-tree__name')].map((el) => el.textContent);

it('a folder that could not be listed is tried again when it is opened again, and not on its own', async () => {
  let broken = true;
  const list = vi.fn(async (path) => {
    if (path === '/') return { list: [dir('/a')] };
    if (broken) throw new Error('timed out');
    return { list: [dir('/a/b')] };
  });
  const tree = () => <DirectoryTree rootPath="/" currentPath="/" isRemote fetchChildren={(path) => list(path)} />;
  const { rerender } = render(tree());
  fireEvent.click(await screen.findByRole('button', { name: 'Expand a' }));
  await waitFor(() => expect(list).toHaveBeenCalledTimes(2));
  for (let i = 0; i < 3; i += 1) rerender(tree());
  await act(async () => {});
  expect(list).toHaveBeenCalledTimes(2);
  broken = false;
  fireEvent.click(screen.getByRole('button', { name: 'Collapse a' }));
  fireEvent.click(screen.getByRole('button', { name: 'Expand a' }));
  await screen.findByText('b');
});

it('a folder made or removed in the file list next to it shows in the tree', async () => {
  const listedRef = { current: null };
  render(<DirectoryTree rootPath="/" currentPath="/" isRemote listedRef={listedRef} fetchChildren={async () => ({ list: [dir('/old')] })} />);
  await screen.findByText('old');
  act(() => listedRef.current('/', [dir('/new'), { type: 'file', path: '/f', name: 'f' }]));
  expect(names()).toEqual(['/', 'new']);
});

it('the tree names the server at its top, marks the folder on the right and brings it into sight', async () => {
  const seen = vi.fn(function scroll() { return this; });
  Element.prototype.scrollIntoView = seen;
  try {
    const list = async (path) => ({ list: path === '/' ? [dir('/a'), dir('/z')] : path === '/z' ? [dir('/z/in')] : [] });
    render(<DirectoryTree rootName="files.example.net" rootPath="/" currentPath="/z/in" isRemote fetchChildren={list} />);
    const target = (await screen.findByText('in')).closest('button');
    expect(names()).toEqual(['files.example.net', 'a', 'z', 'in']);
    expect(target.getAttribute('aria-current')).toBe('true');
    expect(document.querySelectorAll('[aria-current]')).toHaveLength(1);
    await waitFor(() => expect(seen.mock.contexts).toContain(target));
  } finally {
    delete Element.prototype.scrollIntoView;
  }
});

it('a deep folder is brought into sight although the list next to the tree names it before the folders above are read', async () => {
  const seen = vi.fn();
  Element.prototype.scrollIntoView = seen;
  try {
    const listedRef = { current: null };
    let answer;
    const list = async (path) => ({ list: path === '/' ? await new Promise((resolve) => { answer = () => resolve([dir('/a')]); }) : path === '/a' ? [dir('/a/b')] : [] });
    render(<DirectoryTree listedRef={listedRef} rootPath="/" currentPath="/a/b" fetchChildren={list} />);
    act(() => listedRef.current('/a/b', []));
    expect(seen).not.toHaveBeenCalled();
    await act(async () => answer());
    const row = (await screen.findByText('b')).closest('button');
    await waitFor(() => expect(seen.mock.contexts).toEqual([row]));
  } finally {
    delete Element.prototype.scrollIntoView;
  }
});

it('the server list calls a folder "d"', async () => {
  render(<DirectoryTree rootPath="/" currentPath="/" isRemote fetchChildren={async () => ({ list: [{ ...dir('/srv'), type: 'd' }, { type: 'f', path: '/f', name: 'f' }, { type: 'l', path: '/l', name: 'l' }] })} />);
  await screen.findByText('srv');
  expect(names()).toEqual(['/', 'srv']);
});

it('on Linux the local tree takes server files and never uploads what is dropped on it', async () => {
  const props = { onQueueUpload: vi.fn(), onQueueDownload: vi.fn() };
  render(<DirectoryTree rootPath="/" currentPath="/" separator="/" fetchChildren={async () => ({ list: [dir('/home')] })} {...props} />);
  const row = (await screen.findByText('home')).closest('.fs-directory-tree__row');
  expect(row.dataset.localDropTarget).toBe('true');
  vi.spyOn(dragDropStore, 'getActiveDrag').mockReturnValue({ type: 'remote', paths: ['/srv/x'] });
  fireEvent.drop(row);
  await waitFor(() => expect(props.onQueueDownload).toHaveBeenCalledWith(['/srv/x'], '/home'));
  expect(props.onQueueUpload).not.toHaveBeenCalled();
});

it('another server starts with its own tree', async () => {
  vi.resetModules();
  vi.doMock('../components/FileBrowser.jsx', () => ({ default: () => null }));
  const { default: RemotePane } = await import('../components/shell/RemotePane.jsx');
  const { LayoutProvider } = await import('../stores/layoutStore.jsx');
  const pane = (sessionId, folder) => (
    <LayoutProvider>
      <RemotePane client={{ remote: { list: async () => ({ list: [dir(folder)] }) } }} creds={{ sessionId, remotePath: '/' }} remotePath="/" onPersistLayout={vi.fn()} />
    </LayoutProvider>
  );
  const { rerender } = render(pane('s1', '/first-server'));
  await screen.findByText('first-server');
  rerender(pane('s2', '/second-server'));
  await screen.findByText('second-server');
  expect(screen.queryByText('first-server')).toBeNull();
});
