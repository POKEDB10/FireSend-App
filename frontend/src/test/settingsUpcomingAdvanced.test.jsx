// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';

afterEach(cleanup);

const page = (props = {}) => (
  <AdvancedSettings settings={{}} transferSettings={{}} onUpdateSetting={vi.fn()} onUpdateTransferSetting={vi.fn()} {...props} />
);

it('Advanced: Connection hides the unused retry count and keeps both timeouts enabled', () => {
  const onUpdateTransferSetting = vi.fn();
  render(page({ onUpdateTransferSetting }));
  fireEvent.click(screen.getByRole('button', { name: 'Connection' }));
  expect(screen.queryByText(/^Maximum Number of Retries/)).toBeNull();
  expect(screen.getByRole('group', { name: 'Lost connections' })).toBeTruthy();
  const dataTimeout = screen.getByRole('spinbutton', { name: 'Restart a silent transfer after' });
  expect(dataTimeout.disabled).toBe(false);
  expect(screen.getByRole('spinbutton', { name: 'Give up connecting after' }).disabled).toBe(false);
  fireEvent.change(dataTimeout, { target: { value: '125' } });
  expect(onUpdateTransferSetting).toHaveBeenCalledWith('statusTimeoutSecs', 125);
});

it('Advanced: Transfers can increment the active files limit', () => {
  const onUpdateTransferSetting = vi.fn();
  render(page({ onUpdateTransferSetting }));
  fireEvent.click(screen.getByText('Transfers'));
  const files = screen.getByRole('spinbutton', { name: 'Files at the same time' });
  fireEvent.click(within(files.closest('.fs-settings-row')).getByRole('button', { name: /^Increase by/ }));
  expect(onUpdateTransferSetting).toHaveBeenCalledWith('maxParallelFiles', expect.any(Number));
});

it('Advanced: a partial field explains its coverage and saves changes', () => {
  const onUpdateTransferSetting = vi.fn();
  render(page({ onUpdateTransferSetting }));
  fireEvent.click(screen.getByRole('button', { name: 'Connection' }));
  const keepalive = screen.getByRole('spinbutton', { name: 'Send a keep-alive every' });
  expect(keepalive.disabled).toBe(false);
  expect(within(keepalive.closest('.fs-settings-row')).getByText('Used by some kinds of transfer only.')).toBeTruthy();
  fireEvent.change(keepalive, { target: { value: '30' } });
  expect(onUpdateTransferSetting).toHaveBeenCalledWith('keepaliveIntervalSecs', 30);
});

it('Advanced: every listed page contains settings or dedicated controls', () => {
  render(page());
  const nav = screen.getByRole('navigation', { name: 'Settings pages' });
  const categories = within(nav).getAllByRole('button');
  expect(categories.length).toBeGreaterThan(0);

  for (const category of categories) {
    fireEvent.click(category);
    const panel = screen.getByRole('main');
    expect(within(panel).queryByText(/Upcoming/i)).toBeNull();
    const label = category.textContent;
    if (label === 'AI assistants (MCP)') {
      expect(within(panel).getByText('MCP server')).toBeTruthy();
      continue;
    }
    if (label === 'Appearance') {
      expect(within(panel).getByRole('radiogroup', { name: 'Theme' })).toBeTruthy();
      continue;
    }
    if (label === 'General') expect(within(panel).getByRole('button', { name: 'Restore...' })).toBeTruthy();
    const fields = [...panel.querySelectorAll('.fs-settings-row input, .fs-settings-row select, .fs-settings-row [role="switch"]')];
    expect(fields.length, label).toBeGreaterThan(0);
    for (const field of fields) expect(field.disabled).toBe(false);
  }
});

it('Advanced: search matches visible fields only', () => {
  const { rerender } = render(page({ searchQuery: 'Maximum Number of Retries' }));
  expect(screen.queryByText(/^Maximum Number of Retries/)).toBeNull();
  expect(screen.getByText(/No setting matches/)).toBeTruthy();
  expect(screen.queryByText('Connection', { selector: 'nav *' })).toBeNull();
  rerender(page({ searchQuery: 'Restart a silent transfer after' }));
  expect(screen.getByRole('spinbutton', { name: 'Restart a silent transfer after' })).toBeTruthy();
  expect(screen.getByText('Connection', { selector: 'nav *' })).toBeTruthy();
});
