// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';

const remote = vi.hoisted(() => ({ setPermissions: null }));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => ({ remote }) }));
const { default: PermissionsModal } = await import('../components/PermissionsModal.jsx');

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it('every matrix box keeps the numeric field in step, and Apply sends what the field shows', async () => {
  remote.setPermissions = vi.fn(async () => true);
  render(<PermissionsModal isOpen onClose={vi.fn()} remotePath="/srv/app.sh" entryName="app.sh" initialPermissions={0o640} />);
  const numeric = screen.getByDisplayValue('0640');
  const box = (role, i) => within(screen.getByText(role).closest('tr')).getAllByRole('checkbox')[i];
  const steps = [
    ['Owner', 0, '0240'], ['Owner', 1, '0040'], ['Owner', 2, '0140'],
    ['Group', 0, '0100'], ['Group', 1, '0120'], ['Group', 2, '0130'],
    ['Others', 0, '0134'], ['Others', 1, '0136'], ['Others', 2, '0137'],
  ];
  for (const [role, i, text] of steps) {
    fireEvent.click(box(role, i));
    expect(numeric.value, `${role} ${i}`).toBe(text);
  }
  fireEvent.click(screen.getByRole('button', { name: 'Apply changes' }));
  await waitFor(() => expect(remote.setPermissions).toHaveBeenCalledWith('/srv/app.sh', expect.objectContaining({ mode: 0o137 })));
});

it('a half typed number cannot be applied', async () => {
  remote.setPermissions = vi.fn(async () => true);
  render(<PermissionsModal isOpen onClose={vi.fn()} remotePath="/srv/app.sh" entryName="app.sh" initialPermissions={0o640} />);
  const numeric = screen.getByLabelText('Numeric permissions');
  const apply = screen.getByRole('button', { name: 'Apply changes' });
  for (const text of ['', '75', '789', '07555', 'rwx']) {
    fireEvent.change(numeric, { target: { value: text } });
    expect(numeric.value).toBe(text);
    expect(apply.disabled, text).toBe(true);
  }
  fireEvent.change(numeric, { target: { value: '750' } });
  expect(numeric.value).toBe('750');
  fireEvent.click(apply);
  await waitFor(() => expect(remote.setPermissions).toHaveBeenCalledWith('/srv/app.sh', expect.objectContaining({ mode: 0o750 })));
});
