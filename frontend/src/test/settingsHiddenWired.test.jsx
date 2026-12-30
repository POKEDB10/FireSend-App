// @vitest-environment jsdom
import { useState } from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';
import { SimpleSettings } from '../pages/settings/SimpleSettings.jsx';

afterEach(cleanup);

const numberRows = [
  ['Retry attempts', 'Failed transfers', 'Transfers', '1', '50', '1'],
  ['First retry delay', 'Failed transfers', 'Transfers', '100', '60000', '100'],
  ['Longest retry delay', 'Failed transfers', 'Transfers', '1', '600', '1'],
  ['Check a quiet connection after', 'Keep-alive', 'Connection', '1', '7200', '1'],
];
const flushLabel = 'Write downloads to disk before they count as done';
const extensionLabel = 'Ending of unfinished downloads';
const extensionError = 'Use a dot and then letters, digits, . _ or - (for example .part).';

function AdvancedPage({ onUpdateTransferSetting }) {
  const [transferSettings, setTransferSettings] = useState({});
  return (
    <AdvancedSettings
      settings={{}}
      transferSettings={transferSettings}
      onUpdateTransferSetting={(key, value) => {
        onUpdateTransferSetting(key, value);
        setTransferSettings((previous) => ({ ...previous, [key]: value }));
      }}
    />
  );
}

it('shows the six controls in their Advanced groups and saves numeric and switch changes', () => {
  const onUpdateTransferSetting = vi.fn();
  render(<AdvancedPage onUpdateTransferSetting={onUpdateTransferSetting} />);

  for (const [name, groupName, page, min, max, step] of numberRows) {
    fireEvent.click(screen.getByRole('button', { name: page }));
    const group = screen.getByRole('group', { name: groupName });
    const input = within(group).getByRole('spinbutton', { name });
    expect(input.min).toBe(min);
    expect(input.max).toBe(max);
    expect(input.step).toBe(step);
  }
  fireEvent.click(screen.getByRole('button', { name: 'Transfers' }));
  fireEvent.change(screen.getByRole('spinbutton', { name: 'Retry attempts' }), { target: { value: '8' } });
  expect(onUpdateTransferSetting).toHaveBeenCalledWith('retryCap', 8);

  fireEvent.click(screen.getByRole('button', { name: 'Transfers' }));
  const resumption = within(screen.getByRole('group', { name: 'Unfinished downloads' }));
  const flush = resumption.getByRole('checkbox', { name: flushLabel });
  expect(flush.checked).toBe(true);
  fireEvent.click(flush);
  expect(onUpdateTransferSetting).toHaveBeenCalledWith('sftpFsyncBeforeClose', false);
  expect(flush.checked).toBe(false);
  expect(resumption.getByRole('textbox', { name: /^Ending of unfinished downloads/ })).toBeTruthy();
});

it('keeps all six controls out of Simple settings', () => {
  const { rerender } = render(<SimpleSettings settings={{}} transferSettings={{}} />);
  for (const label of [...numberRows.map(([name]) => name), flushLabel, extensionLabel]) {
    expect(screen.queryByText(label)).toBeNull();
    rerender(<SimpleSettings settings={{}} transferSettings={{}} searchQuery={label} />);
    expect(screen.getByText(/No setting matches/)).toBeTruthy();
  }
});

it('saves valid partial download extensions and leaves invalid ones as drafts', () => {
  const onUpdateTransferSetting = vi.fn();
  render(<AdvancedPage onUpdateTransferSetting={onUpdateTransferSetting} />);
  fireEvent.click(screen.getByRole('button', { name: 'Transfers' }));
  const input = screen.getByRole('textbox', { name: /^Ending of unfinished downloads/ });

  fireEvent.change(input, { target: { value: '.part' } });
  expect(onUpdateTransferSetting).toHaveBeenCalledExactlyOnceWith('tempDownloadFileExtension', '.part');

  for (const value of ['part', '.', '.a/b', '.part.', `.${'a'.repeat(32)}`]) {
    fireEvent.change(input, { target: { value } });
    expect(input.value).toBe(value);
    expect(screen.getByRole('alert').textContent).toBe(extensionError);
    expect(onUpdateTransferSetting).toHaveBeenCalledTimes(1);
  }

  fireEvent.change(input, { target: { value: '' } });
  expect(onUpdateTransferSetting.mock.calls).toEqual([
    ['tempDownloadFileExtension', '.part'],
    ['tempDownloadFileExtension', ''],
  ]);
  expect(screen.queryByRole('alert')).toBeNull();
});
