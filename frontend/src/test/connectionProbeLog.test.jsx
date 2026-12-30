// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import ConnectionSidebar from '../components/ConnectionSidebar.jsx';

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it('the connection test log shows the probe latency and auth methods (camelCase payload)', async () => {
  // Real shape: ConnectionProbePayload { host, port, reachable, latencyMs, authMethods, banner } after the desktopClient unwrap.
  const probe = { host: 'files.example.net', port: 22, reachable: true, latencyMs: 42, authMethods: ['publickey', 'password'], banner: null };
  const client = {
    connection: { probe: vi.fn().mockResolvedValue(probe), test: vi.fn().mockResolvedValue({}) },
    presets: { loadSecret: vi.fn(), save: vi.fn(), delete: vi.fn() },
  };
  render(<ConnectionSidebar client={client} creds={null} profiles={[]} onProfilesChange={vi.fn()} onConnected={vi.fn()} onLog={vi.fn()} />);
  fireEvent.change(screen.getByLabelText('Server address'), { target: { value: 'files.example.net' } });
  fireEvent.change(screen.getByLabelText('Username'), { target: { value: 'deploy' } });
  fireEvent.change(screen.getByLabelText('Password'), { target: { value: 'pw' } });
  fireEvent.click(screen.getByRole('button', { name: 'Test connection' }));
  await screen.findByText('Connection handshake successful.');
  expect(client.connection.probe).toHaveBeenCalledTimes(1);
  expect(screen.getByText('Latency: 42 ms')).toBeTruthy();
  expect(screen.getByText('Auth methods: publickey, password')).toBeTruthy();
});
