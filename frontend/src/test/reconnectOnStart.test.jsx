// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { reconnectLast, rememberServer } from '../services/lastServer.js';

afterEach(() => localStorage.clear());

const start = async (reconnectOnStart, profiles) => {
  const client = { settings: { get: async () => ({ reconnectOnStart }) }, presets: { list: async () => profiles } };
  const connect = vi.fn(async () => null);
  const shown = [];
  await reconnectLast(client, connect, (name) => shown.push(name));
  return { connect, shown };
};
const saved = [{ id: 'a', name: 'First' }, { id: 'b', name: 'Web server' }];

it('signs in to the last server when the app starts', async () => {
  rememberServer('b');
  const { connect, shown } = await start(true, saved);
  expect(connect).toHaveBeenCalledExactlyOnceWith(saved[1], { failure: 'Could not reconnect' });
  expect(shown).toEqual(['Web server']);
});

it('a full storage does not stop the app', () => {
  vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('QuotaExceededError'); });
  expect(() => rememberServer('b')).not.toThrow();
  vi.restoreAllMocks();
});

it('does nothing when it is off, when nothing was connected yet, or when the server was deleted', async () => {
  expect((await start(true, saved)).connect).not.toHaveBeenCalled();
  rememberServer('b');
  expect((await start(false, saved)).connect).not.toHaveBeenCalled();
  expect((await start(true, [saved[0]])).connect).not.toHaveBeenCalled();
});
