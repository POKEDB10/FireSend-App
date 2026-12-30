// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import BookmarksBar from '../components/BookmarksBar.jsx';
import { desktopClient } from '../client/desktopClient.js';

let stored = { bookmarksJson: null };
beforeEach(() => {
  localStorage.clear();
  stored = { bookmarksJson: null };
  vi.spyOn(desktopClient.settings, 'get').mockImplementation(async () => stored);
  vi.spyOn(desktopClient.settings, 'set').mockImplementation(async (patch) => { stored = { ...stored, ...patch }; return stored; });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

function setup(props = {}) {
  const onNavigate = vi.fn();
  render(<BookmarksBar isRemote profileId="p1" currentPath="/srv/www/site" onNavigate={onNavigate} {...props} />);
  return onNavigate;
}
const KEY = 'firesend_remote_bookmarks_p1';
const saved = () => JSON.parse(localStorage.getItem(KEY));

it('with nothing saved the remote bar shows the default pins, and a pin opens its folder', async () => {
  const onNavigate = setup();
  await waitFor(() => expect(desktopClient.settings.get).toHaveBeenCalled());
  expect(screen.getByText('Home (~)')).toBeTruthy();
  fireEvent.click(screen.getByText('Logs (/var/log)'));
  expect(onNavigate).toHaveBeenCalledWith('/var/log');
});

it('pins saved in the settings for this profile are shown and cached locally', async () => {
  stored = { bookmarksJson: JSON.stringify({ [KEY]: [{ id: 'b1', label: 'Uploads', path: '/srv/uploads' }] }) };
  setup();
  await screen.findByText('Uploads');
  expect(screen.queryByText('Home (~)')).toBeNull();
  expect(saved()).toEqual([{ id: 'b1', label: 'Uploads', path: '/srv/uploads' }]);
});

it('a local list kept in this browser is used without asking the settings', () => {
  localStorage.setItem('firesend_local_bookmarks', JSON.stringify([{ id: 'l1', label: 'Work', path: 'C:/work' }]));
  const onNavigate = setup({ isRemote: false, profileId: null, currentPath: 'C:/work' });
  expect(desktopClient.settings.get).not.toHaveBeenCalled();
  expect(screen.queryByText('Downloads')).toBeNull();
  fireEvent.click(screen.getByText('Work'));
  expect(onNavigate).toHaveBeenCalledWith('C:/work');
});

it('Pin suggests the folder name; Save adds the pin with a trimmed label and keeps other saved lists', async () => {
  stored = { bookmarksJson: JSON.stringify({ firesend_local_bookmarks: [{ id: 'l1', label: 'Work', path: 'C:/work' }] }) };
  setup();
  await screen.findByText('Home (~)');
  fireEvent.click(screen.getByRole('button', { name: 'Pin this folder' }));
  const field = screen.getByPlaceholderText('Bookmark label');
  expect(field.value).toBe('site');
  fireEvent.change(field, { target: { value: '  Site root  ' } });
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  expect(screen.getByText('Site root')).toBeTruthy();
  expect(saved().at(-1)).toMatchObject({ label: 'Site root', path: '/srv/www/site' });
  await waitFor(() => expect(desktopClient.settings.set).toHaveBeenCalledTimes(1));
  const all = JSON.parse(stored.bookmarksJson);
  expect(all.firesend_local_bookmarks).toEqual([{ id: 'l1', label: 'Work', path: 'C:/work' }]);
  expect(all[KEY].at(-1)).toMatchObject({ label: 'Site root', path: '/srv/www/site' });
  expect(screen.getByRole('button', { name: 'Pin this folder' })).toBeTruthy();
});

it('Save with a blank label adds nothing; Cancel closes the form without adding', async () => {
  setup();
  await screen.findByText('Home (~)');
  fireEvent.click(screen.getByRole('button', { name: 'Pin this folder' }));
  fireEvent.change(screen.getByPlaceholderText('Bookmark label'), { target: { value: '   ' } });
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  expect(screen.getByPlaceholderText('Bookmark label')).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
  expect(screen.queryByPlaceholderText('Bookmark label')).toBeNull();
  expect(screen.getAllByRole('button', { name: 'Unpin' })).toHaveLength(5);
  expect(localStorage.getItem(KEY)).toBeNull();
  expect(desktopClient.settings.set).not.toHaveBeenCalled();
});

it('Unpin removes that pin, saves the list and does not open the folder', async () => {
  const onNavigate = setup();
  await screen.findByText('Home (~)');
  fireEvent.click(screen.getByText('Logs (/var/log)').parentElement.querySelector('[aria-label="Unpin"]'));
  expect(screen.queryByText('Logs (/var/log)')).toBeNull();
  expect(onNavigate).not.toHaveBeenCalled();
  expect(saved().map((b) => b.path)).toEqual(['~', '/etc/nginx', '/var/www', '/tmp']);
  await waitFor(() => expect(JSON.parse(stored.bookmarksJson)[KEY]).toHaveLength(4));
});

it('the late answer for one server does not put its pins on the next one', async () => {
  let answer;
  desktopClient.settings.get.mockImplementationOnce(() => new Promise((resolve) => { answer = resolve; }));
  const { rerender } = render(<BookmarksBar isRemote profileId="p1" currentPath="/srv" onNavigate={vi.fn()} />);
  rerender(<BookmarksBar isRemote profileId="p2" currentPath="/srv" onNavigate={vi.fn()} />);
  await act(async () => answer({ bookmarksJson: JSON.stringify({ [KEY]: [{ id: 'b1', label: 'Uploads', path: '/srv/uploads' }] }) }));
  expect(screen.queryByText('Uploads')).toBeNull();
  expect(screen.getByText('Home (~)')).toBeTruthy();
});

it('a damaged saved list shows the default pins, and Enter on a pin opens its folder', async () => {
  localStorage.setItem(KEY, '{"not":"a list"}');
  const onNavigate = setup();
  const pin = screen.getByRole('button', { name: /^Logs/ });
  const unpin = within(pin.parentElement).getByRole('button', { name: 'Unpin' });
  fireEvent.keyDown(unpin, { key: 'Enter' });
  expect(onNavigate).not.toHaveBeenCalled();
  // jsdom does not dispatch a native button's click on Enter.
  pin.focus();
  expect(document.activeElement).toBe(pin);
  expect(pin.tagName).toBe('BUTTON');
  expect(pin.tabIndex).toBe(0);
  expect(fireEvent.keyDown(pin, { key: 'Enter' })).toBe(true);
  fireEvent.click(pin);
  expect(onNavigate).toHaveBeenCalledTimes(1);
  expect(onNavigate).toHaveBeenCalledWith('/var/log');
  await waitFor(() => expect(desktopClient.settings.get).toHaveBeenCalled());
});
