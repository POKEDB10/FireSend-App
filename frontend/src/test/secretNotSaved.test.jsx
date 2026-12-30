// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

const { default: ConnectionSidebar } = await import('../components/ConnectionSidebar.jsx');

afterEach(cleanup);

function setup(answer) {
  const client = {
    connection: { open: vi.fn().mockResolvedValue({ sessionId: 's1', profileId: 'a', realPath: '/', ...answer }) },
    presets: { loadSecret: vi.fn().mockResolvedValue({}) },
  };
  const onLog = vi.fn();
  const onConnected = vi.fn((creds) => rerender(view(creds)));
  const view = (creds) => (
    <ConnectionSidebar client={client} creds={creds} profiles={[]} selectedProfileId="" onProfilesChange={vi.fn()} onConnected={onConnected} onLog={onLog} />
  );
  const { rerender } = render(view(null));
  fireEvent.change(screen.getByLabelText('Server address'), { target: { value: 'files.example.net' } });
  fireEvent.change(screen.getByLabelText('Username'), { target: { value: 'u' } });
  fireEvent.click(screen.getByRole('button', { name: 'Connect' }));
  return { onLog, onConnected };
}

it('says when the password could not be saved, and stays connected', async () => {
  const { onConnected, onLog } = setup({ secretNotSaved: 'no keyring' });
  const notice = await screen.findByText(/could not be saved on this computer \(no keyring\)/);
  expect(notice.getAttribute('role')).toBe('status');
  expect(onConnected).toHaveBeenCalledTimes(1);
  expect(onLog).toHaveBeenCalledWith(expect.stringMatching(/enter it again after a restart/), 'warn');
});

it('puts the note about an older kind of server key in the log', async () => {
  const { onLog } = setup({ hostKeyNotice: { code: 'HOST_KEY_WEAK_TYPE', keyType: 'ssh-rsa', message: 'older key type' } });
  await waitFor(() => expect(onLog).toHaveBeenCalledWith('older key type', 'warn'));
  expect(screen.queryByText(/could not be saved/)).toBeNull();
});
