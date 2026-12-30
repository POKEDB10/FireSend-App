// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';

const remote = vi.hoisted(() => ({}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => ({ remote, local: {} }) }));
const { default: BatchRenameModal } = await import('../components/BatchRenameModal.jsx');

beforeEach(() => { remote.rename = vi.fn(async () => true); });
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const FILES = [{ name: 'Holiday Photo.JPG' }, { name: 'old-report_v1.txt' }, 'notes'];
function setup(props = {}) {
  const cb = { onClose: vi.fn(), onRenameSuccess: vi.fn() };
  render(<BatchRenameModal isOpen isRemote parentPath="/srv/files" files={FILES} {...cb} {...props} />);
  return cb;
}
const dialog = () => screen.getByRole('dialog');
const tab = (name) => fireEvent.click(within(dialog()).getByRole('button', { name }));
// The preview table: one row per file, original then new name.
const preview = () => [...dialog().querySelectorAll('tbody tr')].map((tr) => [...tr.children].map((td) => td.textContent));
const renameButton = () => within(dialog()).getByRole('button', { name: /^Rename \d+ files?$/ });

it('nothing changes until a rule is set, so Rename is off; Cancel, Close and the backdrop close', () => {
  const cb = setup();
  expect(screen.getByText('Rename files')).toBeTruthy();
  expect(preview()).toEqual([['Holiday Photo.JPG', 'Holiday Photo.JPG'], ['old-report_v1.txt', 'old-report_v1.txt'], ['notes', 'notes']]);
  expect(renameButton().disabled).toBe(true);
  fireEvent.click(within(dialog()).getByRole('button', { name: 'Cancel' }));
  fireEvent.click(within(dialog()).getByRole('button', { name: 'Close' }));
  fireEvent.click(dialog().parentElement);
  expect(cb.onClose).toHaveBeenCalledTimes(3);
  expect(remote.rename).not.toHaveBeenCalled();
});

it('Find and replace ignores case unless Case sensitive is on', () => {
  setup();
  fireEvent.change(screen.getByPlaceholderText('e.g. old_text'), { target: { value: 'photo' } });
  fireEvent.change(screen.getByPlaceholderText('e.g. new_text'), { target: { value: 'Pic' } });
  expect(preview()[0]).toEqual(['Holiday Photo.JPG', 'Holiday Pic.JPG']);
  fireEvent.click(screen.getByRole('checkbox', { name: 'Case sensitive' }));
  expect(preview()[0]).toEqual(['Holiday Photo.JPG', 'Holiday Photo.JPG']);
  expect(renameButton().disabled).toBe(true);
});

it('Regex mode uses the pattern; a broken pattern leaves the names as they are', () => {
  setup();
  fireEvent.click(screen.getByRole('checkbox', { name: 'Use regular expressions' }));
  fireEvent.change(screen.getByPlaceholderText('e.g. old_text'), { target: { value: '_v\\d+' } });
  expect(preview()[1]).toEqual(['old-report_v1.txt', 'old-report.txt']);
  fireEvent.change(screen.getByPlaceholderText('e.g. old_text'), { target: { value: '(' } });
  expect(preview()[1]).toEqual(['old-report_v1.txt', 'old-report_v1.txt']);
});

it('Prefix or suffix wraps the base name and keeps the extension', () => {
  setup();
  tab('Prefix or suffix');
  fireEvent.change(screen.getByPlaceholderText('e.g. v1_'), { target: { value: '2024_' } });
  fireEvent.change(screen.getByPlaceholderText('e.g. _backup'), { target: { value: '_bak' } });
  expect(preview().map((r) => r[1])).toEqual(['2024_Holiday Photo_bak.JPG', '2024_old-report_v1_bak.txt', '2024_notes_bak']);
  expect(renameButton().textContent).toBe('Rename 3 files');
});

it('Numbering counts from the start number with zero padding', () => {
  setup();
  tab('Numbering');
  expect(preview().map((r) => r[1])).toEqual(['file_001.JPG', 'file_002.txt', 'file_003']);
  fireEvent.change(screen.getByPlaceholderText('e.g. photo_'), { target: { value: 'img_' } });
  fireEvent.change(screen.getByLabelText('Start number'), { target: { value: '9' } });
  fireEvent.change(screen.getByLabelText('Zero padding'), { target: { value: '2' } });
  expect(preview().map((r) => r[1])).toEqual(['img_09.JPG', 'img_10.txt', 'img_11']);
});

it('Change case offers lowercase, UPPERCASE, Title, kebab and snake on the base name', () => {
  setup();
  tab('Change case');
  const pick = (label) => { fireEvent.click(screen.getByRole('radio', { name: label })); return preview().map((r) => r[1]); };
  expect(preview().map((r) => r[1])).toEqual(['holiday photo.JPG', 'old-report_v1.txt', 'notes']);
  expect(pick('UPPERCASE.EXT')).toEqual(['HOLIDAY PHOTO.JPG', 'OLD-REPORT_V1.txt', 'NOTES']);
  expect(pick('Title Case.ext')).toEqual(['Holiday Photo.JPG', 'Old-report_v1.txt', 'Notes']);
  expect(pick('kebab-case.ext')).toEqual(['holiday-photo.JPG', 'old-report-v1.txt', 'notes']);
  expect(pick('snake_case.ext')).toEqual(['holiday_photo.JPG', 'old_report_v1.txt', 'notes']);
});

it('Extension sets a new extension with or without the dot', () => {
  setup();
  tab('Extension');
  fireEvent.change(screen.getByPlaceholderText('e.g. .png or .txt'), { target: { value: 'md' } });
  expect(preview().map((r) => r[1])).toEqual(['Holiday Photo.md', 'old-report_v1.md', 'notes.md']);
  fireEvent.change(screen.getByPlaceholderText('e.g. .png or .txt'), { target: { value: '.png' } });
  expect(preview()[0][1]).toBe('Holiday Photo.png');
});

it('Rename renames only the changed files on the server, in order, then reports and closes', async () => {
  const cb = setup();
  fireEvent.change(screen.getByPlaceholderText('e.g. old_text'), { target: { value: 'o' } });
  fireEvent.change(screen.getByPlaceholderText('e.g. new_text'), { target: { value: '0' } });
  expect(renameButton().textContent).toBe('Rename 3 files');
  fireEvent.change(screen.getByPlaceholderText('e.g. old_text'), { target: { value: 'report' } });
  fireEvent.click(renameButton());
  await waitFor(() => expect(cb.onClose).toHaveBeenCalledTimes(1));
  expect(remote.rename.mock.calls).toEqual([['/srv/files', 'old-report_v1.txt', 'old-0_v1.txt']]);
  expect(cb.onRenameSuccess).toHaveBeenCalledTimes(1);
});

it('a failed rename shows the error, keeps the dialog open and does not report success', async () => {
  remote.rename.mockRejectedValueOnce(new Error('Permission denied'));
  const cb = setup();
  tab('Prefix or suffix');
  fireEvent.change(screen.getByPlaceholderText('e.g. v1_'), { target: { value: 'x_' } });
  fireEvent.click(renameButton());
  await screen.findByText('Permission denied');
  expect(remote.rename).toHaveBeenCalledTimes(1);
  expect(cb.onClose).not.toHaveBeenCalled();
  expect(cb.onRenameSuccess).not.toHaveBeenCalled();
});

it('a huge zero padding counts as six', () => {
  setup();
  tab('Numbering');
  fireEvent.change(screen.getByLabelText('Zero padding'), { target: { value: '999999999999' } });
  expect(preview()[0][1]).toBe('file_000001.JPG');
});
