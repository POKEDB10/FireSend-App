// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import ProfilePicker from '../components/ProfilePicker.jsx';
import { desktopClient } from '../client/desktopClient.js';

afterEach(() => { cleanup(); vi.useRealTimers(); vi.restoreAllMocks(); });

const flush = () => act(() => { vi.runAllTimers(); });

it('the profile picker and its new-folder form keep Tab inside, close on Escape one at a time, and give focus back', async () => {
  // Real shape: profile_tree_get returns { rootFolders, rootProfiles } after the client unwrap.
  vi.spyOn(desktopClient.presets, 'profileTreeGet').mockResolvedValue({ rootFolders: [], rootProfiles: [] });
  vi.useFakeTimers();
  render(<ProfilePicker profiles={[]} value="" onChange={vi.fn()} placeholder="New connection..." />);
  const trigger = screen.getByRole('button', { name: 'New connection...' });
  trigger.focus();
  fireEvent.click(trigger);
  flush();
  const picker = screen.getByRole('dialog', { name: 'Saved servers' });
  expect(picker.contains(document.activeElement)).toBe(true);
  for (let i = 0; i < 30; i += 1) fireEvent.keyDown(document.activeElement, { key: 'Tab' });
  expect(picker.contains(document.activeElement)).toBe(true);

  fireEvent.click(screen.getByText('New folder'));
  flush();
  const form = screen.getByRole('dialog', { name: 'Create new folder' });
  expect(form.contains(document.activeElement)).toBe(true);
  for (let i = 0; i < 10; i += 1) fireEvent.keyDown(document.activeElement, { key: 'Tab' });
  expect(form.contains(document.activeElement)).toBe(true);
  fireEvent.keyDown(document.activeElement, { key: 'Escape' });
  expect(screen.queryByRole('dialog', { name: 'Create new folder' })).toBeNull();
  expect(screen.getByRole('dialog', { name: 'Saved servers' })).toBeTruthy();

  fireEvent.keyDown(document.activeElement, { key: 'Escape' });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(document.activeElement).toBe(trigger);
});

it('without a mouse: a server is a button, and Escape closes only the move dialog', async () => {
  const profile = { id: 'p1', name: 'Web', host: 'web.example', username: 'u', tags: [] };
  const tree = vi.spyOn(desktopClient.presets, 'profileTreeGet').mockResolvedValue({ rootFolders: [], rootProfiles: [profile] });
  const list = vi.spyOn(desktopClient.folders, 'list');
  const onChange = vi.fn();
  render(<ProfilePicker profiles={[profile]} value="" onChange={onChange} placeholder="New connection..." />);
  fireEvent.click(screen.getByRole('button', { name: 'New connection...' }));
  const server = await screen.findByRole('button', { name: 'Web' });
  // One question for the tree, which holds the folders too.
  expect(tree).toHaveBeenCalledTimes(1);
  expect(list).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: 'Move to...' }));
  const move = screen.getByRole('dialog', { name: 'Move Web' });
  await vi.waitFor(() => expect(move.contains(document.activeElement)).toBe(true));
  fireEvent.keyDown(document.activeElement, { key: 'Escape' });
  expect(screen.queryByRole('dialog', { name: 'Move Web' })).toBeNull();
  expect(screen.getByRole('dialog', { name: 'Saved servers' })).toBeTruthy();
  fireEvent.click(server);
  expect(onChange).toHaveBeenCalledWith('p1');
});
