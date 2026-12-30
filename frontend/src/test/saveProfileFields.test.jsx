// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import ConnectionSidebar from '../components/ConnectionSidebar.jsx';

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it('Save sends SFTP and the selected conflict policies; there is no compression box (nothing reads it)', async () => {
  const client = {
    connection: { open: vi.fn() },
    presets: { loadSecret: vi.fn().mockResolvedValue(null), save: vi.fn().mockResolvedValue({ id: 'p9', name: 'Box' }), delete: vi.fn() },
  };
  render(<ConnectionSidebar client={client} creds={null} profiles={[]} onProfilesChange={vi.fn()} onConnected={vi.fn()} onLog={vi.fn()} />);
  fireEvent.change(screen.getByLabelText('Server address'), { target: { value: 'files.example.net' } });
  fireEvent.change(screen.getByLabelText('Username'), { target: { value: 'deploy' } });
  fireEvent.click(screen.getByRole('button', { name: 'More options' }));
  expect(screen.queryByLabelText('Compress traffic (helps on slow connections)')).toBeNull();
  const upload = screen.getByLabelText('If an uploaded file already exists');
  const download = screen.getByLabelText('If a downloaded file already exists');
  for (const select of [upload, download]) {
    expect(Array.from(select.options, (option) => [option.textContent, option.value])).toEqual([
      ['Use the app setting', ''],
      ['Replace it', 'overwrite'],
      ['Keep both', 'rename'],
      ['Skip it', 'skip'],
    ]);
  }
  fireEvent.change(upload, { target: { value: screen.getAllByRole('option', { name: 'Keep both' })[0].value } });
  fireEvent.change(download, { target: { value: 'skip' } });
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  await waitFor(() => expect(client.presets.save).toHaveBeenCalled());
  expect(client.presets.save.mock.calls[0][0]).toMatchObject({
    protocol: 'sftp',
    compression: null,
    transferSettings: { uploadConflictPolicy: 'rename', downloadConflictPolicy: 'skip' },
  });
});

async function saveNewServer(choice) {
  const client = {
    connection: { open: vi.fn() },
    presets: { loadSecret: vi.fn().mockResolvedValue(null), save: vi.fn().mockResolvedValue({ id: 'p9', name: 'Box' }), delete: vi.fn() },
  };
  render(<ConnectionSidebar client={client} creds={null} profiles={[]} onProfilesChange={vi.fn()} onConnected={vi.fn()} onLog={vi.fn()} />);
  fireEvent.change(screen.getByLabelText('Server address'), { target: { value: 'files.example.net' } });
  fireEvent.change(screen.getByLabelText('Username'), { target: { value: 'deploy' } });
  fireEvent.click(screen.getByRole('button', { name: 'More options' }));
  const verify = screen.getByLabelText('Check every file with SHA-256 after transfer');
  expect(Array.from(verify.options, (option) => option.textContent)).toEqual(['Use the app setting', 'Always', 'Never']);
  if (choice) fireEvent.change(verify, { target: { value: choice } });
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  await waitFor(() => expect(client.presets.save).toHaveBeenCalledTimes(1));
  return client.presets.save.mock.calls[0][0].transferSettings.integrityVerifySha256;
}

it.each([[null, null], ['on', true], ['off', false]])(
  'the SHA-256 choice %s saves %s (null follows the app-wide setting)', async (choice, saved) => {
    expect(await saveNewServer(choice)).toBe(saved);
  },
);
