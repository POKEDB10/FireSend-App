// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

const remote = vi.hoisted(() => ({}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => ({ remote, local: {} }) }));
const { default: BatchRenameModal } = await import('../components/BatchRenameModal.jsx');

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

/** Renames with a server that answers after a moment; the most requests that were open at one time. */
async function run(files, find, replace, fails = () => false) {
  let open = 0;
  let most = 0;
  remote.rename = vi.fn(async (_dir, from) => {
    open += 1;
    most = Math.max(most, open);
    await new Promise((resolve) => { setTimeout(resolve, 5); });
    open -= 1;
    if (fails(from)) throw new Error('refused');
  });
  const cb = { onClose: vi.fn(), onRenameSuccess: vi.fn(), onStopped: vi.fn() };
  render(<BatchRenameModal isOpen isRemote parentPath="/srv" files={files.map((name) => ({ name }))} {...cb} />);
  fireEvent.change(screen.getByPlaceholderText('e.g. old_text'), { target: { value: find } });
  fireEvent.change(screen.getByPlaceholderText('e.g. new_text'), { target: { value: replace } });
  fireEvent.click(screen.getByRole('button', { name: /^Rename \d+ files?$/ }));
  await waitFor(() => expect(cb.onClose.mock.calls.length + cb.onStopped.mock.calls.length).toBe(1));
  return { most, cb, sent: remote.rename.mock.calls.map(([, from]) => from) };
}

const NAMES = Array.from({ length: 30 }, (_, n) => `old${n}.txt`);

it('files on a server are renamed four at a time, each once', async () => {
  const { most, cb, sent } = await run(NAMES, 'old', 'new');
  expect(most).toBe(4);
  expect(sent).toEqual(NAMES);
  expect(cb.onRenameSuccess).toHaveBeenCalledTimes(1);
});

it('one after the other when a new name is still in use by the next file', async () => {
  const { most, sent } = await run(['a.txt', 'aa.txt', 'aaa.txt'], 'a.txt', 'aa.txt');
  expect(most).toBe(1);
  expect(sent).toEqual(['aaa.txt', 'aa.txt', 'a.txt']);
});

it('after an error nothing new is started, and the file that failed is named', async () => {
  const { cb, sent } = await run(NAMES, 'old', 'new', (from) => from === 'old5.txt');
  expect(sent.length).toBeLessThan(10);
  expect(cb.onClose).not.toHaveBeenCalled();
  expect(screen.getByText(new RegExp(`Stopped at "old5.txt" after ${sent.length - 1} of 30 renames: refused`))).toBeTruthy();
});
