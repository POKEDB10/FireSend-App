// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

// The picker is a pop-up tree; a plain select does for choosing.
vi.mock('../components/ProfilePicker.jsx', () => ({
  default: ({ profiles, value, onChange }) => (
    <select aria-label="Saved connection" value={value} onChange={(event) => onChange(event.target.value)}>
      {profiles.map((profile) => <option key={profile.id} value={profile.id}>{profile.name}</option>)}
    </select>
  ),
}));
const { default: ConnectionSidebar } = await import('../components/ConnectionSidebar.jsx');

afterEach(cleanup);

const box = (id, host) => ({ id, name: id, host, port: 22, username: 'u', authKind: 'password', defaultRemotePath: '/' });
function setup(profiles, selectedProfileId) {
  const stored = new Map(profiles.map((profile) => [profile.id, profile]));
  const client = {
    connection: { open: vi.fn().mockResolvedValue({ sessionId: 's1', profileId: 'a', realPath: '/' }) },
    presets: {
      loadSecret: vi.fn().mockResolvedValue({ password: 'pw' }),
      save: vi.fn(async (profile) => {
        const saved = { ...profile, id: profile.id || 'new1' };
        stored.set(saved.id, saved);
        return saved;
      }),
      delete: vi.fn(),
    },
  };
  const onLog = vi.fn();
  let shown = profiles;
  let selected = selectedProfileId;
  const view = () => (
    <ConnectionSidebar client={client} creds={null} profiles={shown} selectedProfileId={selected} onProfilesChange={refresh} onConnected={vi.fn()} onLog={onLog} />
  );
  const { rerender } = render(view());
  async function refresh() {
    shown = [...stored.values()].map((profile) => ({ ...profile }));
    await act(async () => rerender(view()));
  }
  const select = (id) => { selected = id; rerender(view()); };
  return { client, onLog, refresh, select };
}
const address = () => screen.getByLabelText('Server address');
const typeAddress = (value) => fireEvent.change(address(), { target: { value } });
const save = async (onLog) => {
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  await waitFor(() => expect(onLog).toHaveBeenCalledWith(expect.stringMatching(/^Saved profile/), 'ok'));
};

it('Save keeps the edit in the form, so Connect uses it', async () => {
  const { client, onLog } = setup([box('a', 'old.example.net')], null);
  fireEvent.change(screen.getByLabelText('Saved connection'), { target: { value: 'a' } });
  await waitFor(() => expect(address().value).toBe('old.example.net'));
  typeAddress('new.example.net');
  await save(onLog);
  await act(async () => {});
  expect(address().value).toBe('new.example.net');
  fireEvent.click(screen.getByRole('button', { name: 'Connect' }));
  await waitFor(() => expect(client.connection.open).toHaveBeenCalled());
  expect(client.connection.open.mock.calls[0][0].profile).toMatchObject({ id: 'a', host: 'new.example.net' });
});

it('a new connection stays in the form after Save, and a second Save changes the same one', async () => {
  const { client, onLog } = setup([], '');
  typeAddress('files.example.net');
  fireEvent.change(screen.getByLabelText('Username'), { target: { value: 'u' } });
  await save(onLog);
  await act(async () => {});
  expect(address().value).toBe('files.example.net');
  onLog.mockClear();
  await save(onLog);
  expect(client.presets.save.mock.calls[1][0].id).toBe('new1');
});

it('of two quick choices the last one fills the form', async () => {
  const { client, select } = setup([box('a', 'a.example.net'), box('b', 'b.example.net')], null);
  let answerA;
  client.presets.loadSecret.mockImplementation((id) => (id === 'a' ? new Promise((resolve) => { answerA = resolve; }) : Promise.resolve(null)));
  select('a');
  select('b');
  await waitFor(() => expect(address().value).toBe('b.example.net'));
  await act(async () => answerA(null));
  expect(address().value).toBe('b.example.net');
});

it('a refreshed list does not undo what is typed', async () => {
  const { refresh } = setup([box('a', 'a.example.net')], 'a');
  await waitFor(() => expect(address().value).toBe('a.example.net'));
  typeAddress('typed.example.net');
  await refresh();
  expect(address().value).toBe('typed.example.net');
});

it('a save that ends after another connection was chosen does not mix the two', async () => {
  const { client, onLog } = setup([box('a', 'a.example.net'), box('b', 'b.example.net')], 'a');
  await waitFor(() => expect(address().value).toBe('a.example.net'));
  let finish;
  client.presets.save.mockImplementationOnce((profile) => new Promise((resolve) => { finish = () => resolve(profile); }));
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  await waitFor(() => expect(client.presets.save).toHaveBeenCalled());
  fireEvent.change(screen.getByLabelText('Saved connection'), { target: { value: 'b' } });
  await waitFor(() => expect(address().value).toBe('b.example.net'));
  finish();
  await waitFor(() => expect(onLog).toHaveBeenCalledWith(expect.stringMatching(/^Saved profile/), 'ok'));
  fireEvent.click(screen.getByRole('button', { name: 'Connect' }));
  await waitFor(() => expect(client.connection.open).toHaveBeenCalled());
  expect(client.connection.open.mock.calls[0][0].profile).toMatchObject({ id: 'b', host: 'b.example.net' });
});

it('two quick clicks on Save store a new connection once', async () => {
  const { client, onLog } = setup([], '');
  typeAddress('files.example.net');
  fireEvent.change(screen.getByLabelText('Username'), { target: { value: 'u' } });
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  await save(onLog);
  expect(client.presets.save).toHaveBeenCalledTimes(1);
});

it('a whole address typed as the server never becomes the name of the connection', async () => {
  const { client } = setup([], '');
  typeAddress('sftp://alice:examplePassword@files.example.net');
  fireEvent.click(screen.getByRole('button', { name: 'Connect' }));
  await waitFor(() => expect(client.connection.open).toHaveBeenCalled());
  expect(client.connection.open.mock.calls[0][0].profile).toMatchObject({ name: 'files.example.net', host: 'files.example.net', username: 'alice' });
});
