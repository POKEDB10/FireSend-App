// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import ConnectionSidebar from '../components/ConnectionSidebar.jsx';

const profile = {
  id: 'web', name: 'Web server', host: 'files.example.com', username: 'deploy', port: 22, authKind: 'password',
};
const creds = {
  profileId: profile.id, sessionId: 'session-1', host: profile.host, username: profile.username, port: profile.port,
};

afterEach(() => {
  cleanup();
  localStorage.removeItem('firesend.hideDisconnectedHint.v1');
});

function setup(props = {}) {
  return render(
    <ConnectionSidebar
      client={{ presets: { loadSecret: vi.fn().mockResolvedValue(null) } }}
      profiles={[]}
      creds={creds}
      {...props}
    />,
  );
}

it.each([0, undefined])('hides the transfer count when activeCount is %s', (activeCount) => {
  setup({ activeCount });
  expect(screen.queryByText(/running/)).toBeNull();
});

it.each([
  [1, '1 transfer in the queue'],
  [3, '3 transfers in the queue'],
])('shows the transfer count when activeCount is %s', (activeCount, label) => {
  setup({ activeCount });
  expect(screen.getByText(label)).toBeTruthy();
});

it('opens an empty new connection form while keeping the current connection', async () => {
  const onDisconnected = vi.fn();
  setup({ profiles: [profile], onDisconnected });
  const edit = screen.getByRole('button', { name: 'Edit details' });
  fireEvent.click(edit);
  await waitFor(() => {
    expect(screen.getByLabelText('Name').value).toBe(profile.name);
    expect(screen.getByLabelText('Server address').value).toBe(profile.host);
  });
  fireEvent.click(edit);
  expect(screen.queryByLabelText('Server address')).toBeNull();

  fireEvent.click(screen.getByRole('button', { name: 'New connection', exact: true }));
  expect(screen.getByLabelText('Name').value).toBe('');
  expect(screen.getByLabelText('Server address').value).toBe('');
  expect(screen.getByText(`Connected to ${creds.host}`)).toBeTruthy();
  expect(onDisconnected).not.toHaveBeenCalled();
});

it('still toggles Edit details and offers exactly one working Disconnect button', () => {
  const onDisconnected = vi.fn();
  setup({ onDisconnected });
  const edit = screen.getByRole('button', { name: 'Edit details' });
  fireEvent.click(edit);
  expect(screen.getByLabelText('Server address')).toBeTruthy();
  const disconnect = screen.getAllByRole('button', { name: 'Disconnect', exact: true });
  expect(disconnect).toHaveLength(1);
  fireEvent.click(disconnect[0]);
  expect(onDisconnected).toHaveBeenCalledTimes(1);
  fireEvent.click(edit);
  expect(screen.queryByLabelText('Server address')).toBeNull();
});
