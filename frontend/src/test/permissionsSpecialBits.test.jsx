// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';

const remote = vi.hoisted(() => ({}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => ({ remote }) }));
const { default: PermissionsModal } = await import('../components/PermissionsModal.jsx');

beforeEach(() => { remote.setPermissions = vi.fn(async () => true); });
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const NOTE = 'Recursive apply changes only the rwx bits: every item, this one included, keeps its own setuid, setgid and sticky bits.';
const setup = (props) => render(<PermissionsModal isOpen onClose={vi.fn()} remotePath="/srv/x" entryName="x" {...props} />);
const numeric = () => screen.getByDisplayValue(/^[0-7]{4}$/);
const apply = () => fireEvent.click(screen.getByRole('button', { name: 'Apply changes' }));
const sentMode = async (mode) => waitFor(() => expect(remote.setPermissions).toHaveBeenCalledWith('/srv/x', expect.objectContaining({ mode })));

it('a setuid file shows 4755 and keeps the bit when a box changes', async () => {
  setup({ initialPermissions: 0o4755 });
  expect(numeric().value).toBe('4755');
  fireEvent.click(within(screen.getByText('Group').closest('tr')).getAllByRole('checkbox')[1]);
  expect(numeric().value).toBe('4775');
  apply();
  await sentMode(0o4775);
});

it('a setgid folder (string mode) keeps the bit through a preset', async () => {
  setup({ initialPermissions: '2775', isDir: true });
  expect(numeric().value).toBe('2775');
  fireEvent.click(screen.getByRole('button', { name: '755 (Dir)' }));
  expect(numeric().value).toBe('2755');
  apply();
  await sentMode(0o2755);
});

it('typing four digits sets the special bits; typing three clears them', async () => {
  setup({ initialPermissions: 0o755, isDir: true });
  fireEvent.change(numeric(), { target: { value: '1777' } });
  apply();
  await sentMode(0o1777);
  remote.setPermissions.mockClear();
  fireEvent.change(numeric(), { target: { value: '750' } });
  apply();
  await sentMode(0o750);
});

it('recursive apply sends only the rwx bits and says each item keeps its own special bits', async () => {
  setup({ initialPermissions: 0o2775, isDir: true });
  fireEvent.click(screen.getByRole('checkbox', { name: 'Apply to everything inside' }));
  expect(screen.getByText(NOTE)).toBeTruthy();
  apply();
  await waitFor(() => expect(remote.setPermissions).toHaveBeenCalledWith('/srv/x', expect.objectContaining({ mode: 0o775, recursive: true })));
});

it('no note for a plain folder', () => {
  setup({ initialPermissions: 0o755, isDir: true });
  fireEvent.click(screen.getByRole('checkbox', { name: 'Apply to everything inside' }));
  expect(screen.queryByText(NOTE)).toBeNull();
  expect(numeric().value).toBe('0755');
});
