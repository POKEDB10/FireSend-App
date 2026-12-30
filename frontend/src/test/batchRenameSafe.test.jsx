// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

const client = vi.hoisted(() => ({ remote: {}, local: {} }));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
const { default: BatchRenameModal } = await import('../components/BatchRenameModal.jsx');

// A folder that, like the app, refuses a name in use.
let folder;
const move = (from, to) => {
  if (!folder.has(from)) throw new Error(`${from} not found`);
  if (from !== to && folder.has(to)) throw new Error(`'${to}' already exists; nothing was renamed.`);
  folder.set(to, folder.get(from));
  folder.delete(from);
};
beforeEach(() => {
  folder = new Map();
  client.remote.rename = vi.fn(async (_dir, from, to) => move(from, to));
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

function setup(names, props = {}) {
  names.forEach((name) => folder.set(name, name));
  const cb = { onClose: vi.fn(), onRenameSuccess: vi.fn(), onStopped: vi.fn() };
  render(<BatchRenameModal isOpen isRemote parentPath="/srv" files={names.map((name) => ({ name, path: `/srv/${name}` }))} {...cb} {...props} />);
  return cb;
}
const tab = (name) => fireEvent.click(screen.getByRole('button', { name }));
const type = (placeholder, value) => fireEvent.change(screen.getByPlaceholderText(placeholder), { target: { value } });
const go = () => screen.getByRole('button', { name: /^Rename \d+ files?$/ });
const find = 'e.g. old_text';
const replace = 'e.g. new_text';

it('numbering files that already have such names moves each one out of the way first', async () => {
  const cb = setup(['new.txt', 'file_001.txt', 'file_002.txt']);
  tab('Numbering');
  fireEvent.click(go());
  await waitFor(() => expect(cb.onRenameSuccess).toHaveBeenCalledTimes(1));
  expect([...folder].sort()).toEqual([['file_001.txt', 'new.txt'], ['file_002.txt', 'file_001.txt'], ['file_003.txt', 'file_002.txt']]);
});

it('files that swap their names end up swapped, with no temporary name left', async () => {
  const cb = setup(['file_002', 'file_001']);
  tab('Numbering');
  fireEvent.click(go());
  await waitFor(() => expect(cb.onRenameSuccess).toHaveBeenCalledTimes(1));
  expect([...folder].sort()).toEqual([['file_001', 'file_002'], ['file_002', 'file_001']]);
});

it('two files that would get one name are named before anything is renamed', () => {
  setup(['a1.txt', 'a2.txt']);
  fireEvent.click(screen.getByRole('checkbox', { name: 'Use regular expressions' }));
  type(find, '\\d');
  expect(screen.getByRole('alert').textContent).toBe('Two files would be called "a.txt".');
  expect(go().disabled).toBe(true);
});

it('Windows names that differ only in letter case count as one, server names do not', () => {
  setup(['A.txt', 'b.txt'], { isRemote: false, parentPath: 'C:\\work', files: [{ name: 'A.txt' }, { name: 'b.txt' }] });
  type(find, 'b');
  type(replace, 'a');
  expect(go().disabled).toBe(true);
  cleanup();
  setup(['A.txt', 'b.txt']);
  type(find, 'b');
  type(replace, 'a');
  expect(go().disabled).toBe(false);
});

it('only what the rule changes is renamed: spaces in other names stay, and "$" is a normal character', async () => {
  const cb = setup([' spaced ', 'cost.txt']);
  expect(go().disabled).toBe(true);
  type(find, 'cost');
  type(replace, '$&$$');
  fireEvent.click(go());
  await waitFor(() => expect(cb.onRenameSuccess).toHaveBeenCalledTimes(1));
  expect([...folder.keys()].sort()).toEqual([' spaced ', '$&$$.txt']);
});

it('a broken pattern is explained', () => {
  setup(['a']);
  fireEvent.click(screen.getByRole('checkbox', { name: 'Use regular expressions' }));
  type(find, '(');
  expect(screen.getByRole('alert').textContent).toContain('Invalid regular expression');
});

it('an error halfway says how far it got, refreshes the list and does not start again from old names', async () => {
  const cb = setup(['a', 'b', 'c']);
  folder.set('x_b', 'in the way');
  tab('Prefix or suffix');
  type('e.g. v1_', 'x_');
  fireEvent.click(go());
  await screen.findByText(/^Stopped at "b" after 1 of 3 renames: 'x_b' already exists/);
  expect(cb.onStopped).toHaveBeenCalledTimes(1);
  expect(cb.onRenameSuccess).not.toHaveBeenCalled();
  expect(go().disabled).toBe(true);
});

it('the window stays open while files are being renamed', async () => {
  let finish;
  client.remote.rename = vi.fn(() => new Promise((resolve) => { finish = resolve; }));
  const cb = setup(['a']);
  tab('Prefix or suffix');
  type('e.g. v1_', 'x_');
  fireEvent.click(go());
  fireEvent.click(screen.getByRole('button', { name: 'Close' }));
  fireEvent.click(screen.getByRole('dialog').parentElement);
  fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
  expect(cb.onClose).not.toHaveBeenCalled();
  finish(true);
  await waitFor(() => expect(cb.onClose).toHaveBeenCalledTimes(1));
});
