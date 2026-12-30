// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

// desktopClient.local has rename(localPath, newName) (local_rename); there is no renamePath.
const local = vi.hoisted(() => ({ rename: null }));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => ({ remote: {}, local }) }));
const { default: BatchRenameModal } = await import('../components/BatchRenameModal.jsx');

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it.each([
  ['C:\\work\\photos', 'C:\\work\\photos\\a.txt'],
  ['C:\\', 'C:\\a.txt'],
  ['/home/me/photos', '/home/me/photos/a.txt'],
])('local batch rename in %s renames each file through local.rename', async (parentPath, fullOld) => {
  local.rename = vi.fn(async () => true);
  const onClose = vi.fn();
  const onRenameSuccess = vi.fn();
  render(<BatchRenameModal isOpen isRemote={false} parentPath={parentPath} files={[{ name: 'a.txt' }]} onClose={onClose} onRenameSuccess={onRenameSuccess} />);
  fireEvent.click(screen.getByRole('button', { name: 'Prefix or suffix' }));
  fireEvent.change(screen.getByPlaceholderText('e.g. v1_'), { target: { value: 'x_' } });
  fireEvent.click(screen.getByRole('button', { name: 'Rename 1 file' }));
  await waitFor(() => expect(onRenameSuccess).toHaveBeenCalledTimes(1));
  expect(local.rename).toHaveBeenCalledWith(fullOld, 'x_a.txt');
  expect(onClose).toHaveBeenCalledTimes(1);
});
