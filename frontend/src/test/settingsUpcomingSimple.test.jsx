// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';
import { SimpleSettings } from '../pages/settings/SimpleSettings.jsx';

afterEach(cleanup);
const rowOf = (el) => el.closest('.fs-settings-row');
const page = (props = {}, page = SimpleSettings) => {
  const Page = page;
  return <Page settings={{}} transferSettings={{}} onUpdateSetting={vi.fn()} onUpdateTransferSetting={vi.fn()} {...props} />;
};

it('Simple: unwired rows are absent and do not match search', () => {
  const { rerender } = render(page());
  for (const label of [
    'Play audio chime on queue completion',
    'Delete files without asking',
    'Default Archive Format',
    'Code Editor Font Size',
    'Enable word wrapping in editor',
    'Large File Preview (>100 MB) Action',
    'Auto-reconnect on dropped connection',
  ]) {
    expect(screen.queryByText(label)).toBeNull();
  }
  expect(screen.queryByText(/Upcoming/i)).toBeNull();
  rerender(page({ searchQuery: 'audio chime' }));
  expect(screen.getByText(/No setting matches/)).toBeTruthy();
});

it('Advanced: Keep the PC awake during transfers is live, on by default, and saves', () => {
  const onUpdateSetting = vi.fn();
  render(page({ onUpdateSetting }, AdvancedSettings));
  const sleep = screen.getByLabelText('Keep the PC awake during transfers');
  expect(sleep.disabled).toBe(false);
  expect.soft(sleep.checked).toBe(true);
  expect(within(rowOf(sleep)).queryByText(/^Upcoming/)).toBeNull();
  fireEvent.click(sleep);
  expect(onUpdateSetting).toHaveBeenCalledWith('preventSystemSleepDuringTransfer', false);
});

it('Advanced respects a saved sleep preference in either direction', () => {
  const onUpdateSetting = vi.fn();
  const { rerender } = render(page({ onUpdateSetting, settings: { preventSystemSleepDuringTransfer: true } }, AdvancedSettings));
  const sleep = screen.getByLabelText('Keep the PC awake during transfers');
  expect(sleep.checked).toBe(true);
  fireEvent.click(sleep);
  expect(onUpdateSetting).toHaveBeenLastCalledWith('preventSystemSleepDuringTransfer', false);
  rerender(page({ onUpdateSetting, settings: { preventSystemSleepDuringTransfer: false } }, AdvancedSettings));
  expect(sleep.checked).toBe(false);
  fireEvent.click(sleep);
  expect(onUpdateSetting).toHaveBeenLastCalledWith('preventSystemSleepDuringTransfer', true);
});

it('Simple: a wired setting stays live and saves', () => {
  const onUpdateSetting = vi.fn();
  render(page({ onUpdateSetting }));
  const tray = screen.getByLabelText('Keep running in the tray when closed');
  expect(tray.disabled).toBe(false);
  expect(within(rowOf(tray)).queryByText(/^Upcoming/)).toBeNull();
  fireEvent.click(tray);
  expect(onUpdateSetting).toHaveBeenCalledWith('closeToTrayWhenIdle', true);
});

it('Advanced: the download limit is enabled and increasing it calls the update handler', () => {
  const onUpdateTransferSetting = vi.fn();
  render(page({ onUpdateTransferSetting }, AdvancedSettings));
  fireEvent.click(screen.getByRole('button', { name: 'Transfers' }));
  const label = screen.getByText('Download limit');
  expect(screen.getByRole('spinbutton', { name: 'Upload limit' }).disabled).toBe(false);
  expect(screen.getByRole('spinbutton', { name: 'Download limit' }).disabled).toBe(false);
  expect(within(rowOf(screen.getByText('Upload: the file is already on the server'))).getByRole('combobox').disabled).toBe(false);
  fireEvent.click(within(rowOf(label)).getByRole('button', { name: 'Increase by 0.1' }));
  expect(onUpdateTransferSetting).toHaveBeenCalledWith('downloadBandwidthLimitKbps', 98);
});

it('Simple: a wired transfer setting (checksum) stays live and saves', () => {
  const onUpdateTransferSetting = vi.fn();
  render(page({ onUpdateTransferSetting, transferSettings: { integrityVerifySha256: true } }));
  const sha = screen.getByLabelText('Check files after a transfer');
  expect(sha.disabled).toBe(false);
  fireEvent.click(sha);
  expect(onUpdateTransferSetting).toHaveBeenCalledWith('integrityVerifySha256', false);
});
