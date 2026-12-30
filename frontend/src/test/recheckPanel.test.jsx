// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
import { invoke } from '@tauri-apps/api/core';
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
import IntegrityRecheckModal from '../components/IntegrityRecheckModal.jsx';

// Real shape: ApiResponse<RecheckSummary> (src-tauri/src/recheck.rs, snake_case fields), via a direct invoke.
const item = (rel, status, size, remoteSize, detail = null) => ({
  relative_path: rel, local_path: `C:\\work\\${rel}`, remote_path: `/srv/${rel}`,
  local_size: size, remote_size: remoteSize, status, local_hash: null, remote_hash: null, detail,
});
const SUMMARY = {
  total_files: 3, matched_files: 1, mismatched_files: 1, missing_files: 1,
  verification_mode: 'sha256_cryptographic', exec_enabled: true,
  items: [item('README.md', 'matched', 10, 10), item('app.js', 'mismatch', 20, 21, 'SHA-256 differs'), item('schema.sql', 'missing_remote', 30, null)],
};
const props = (over = {}) => ({ open: true, onClose: vi.fn(), onRepairFiles: vi.fn(), profileId: 'p1', localPath: 'C:\\work', remotePath: '/srv', ...over });

beforeEach(() => { invoke.mockReset(); invoke.mockResolvedValue({ ok: true, data: SUMMARY, error: null, code: null }); });
afterEach(cleanup);

it('the panel uses the shared modal card look, so it has a background', async () => {
  render(<IntegrityRecheckModal {...props()} />);
  await screen.findByText('app.js');
  const panel = document.querySelector('.fs-recheck-modal');
  expect(panel.classList.contains('fs-modal-card')).toBe(true);
  expect(invoke).toHaveBeenCalledWith('transfer_recheck_integrity', { input: { profile_id: 'p1', local_path: 'C:\\work', remote_path: '/srv', every_byte: false } });
});

it('filters, repairs only the damaged files, and closes', async () => {
  const p = props();
  render(<IntegrityRecheckModal {...p} />);
  await screen.findByText('app.js');
  fireEvent.click(screen.getByRole('tab', { name: 'Same (1)' }));
  expect(screen.queryByText('app.js')).toBeNull();
  expect(screen.getByText('README.md')).toBeTruthy();
  fireEvent.click(screen.getByRole('tab', { name: 'Damaged (2)' }));
  expect(screen.queryByText('README.md')).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Upload 2 damaged files again' }));
  expect(p.onRepairFiles).toHaveBeenCalledWith([SUMMARY.items[1], SUMMARY.items[2]]);
  expect(p.onClose).toHaveBeenCalledTimes(1);
});

it('Close and the x button both close', async () => {
  const p = props();
  render(<IntegrityRecheckModal {...p} />);
  await screen.findByText('app.js');
  fireEvent.click(screen.getAllByRole('button', { name: 'Close' })[1]);
  fireEvent.click(screen.getAllByRole('button', { name: 'Close' })[0]);
  expect(p.onClose).toHaveBeenCalledTimes(2);
});

it('shows the backend error when the recheck returns ok:false', async () => {
  invoke.mockResolvedValue({ ok: false, data: null, error: 'Remote path not found', code: 'not_found' });
  render(<IntegrityRecheckModal {...props()} />);
  await screen.findByText('Remote path not found');
});

it('a folder with thousands of files shows the first 500 and says so; the filter still searches all of them', async () => {
  const items = Array.from({ length: 1200 }, (_, i) => item(`f${i}.txt`, 'matched', 1, 1));
  invoke.mockResolvedValue({ ok: true, data: { ...SUMMARY, total_files: 1200, matched_files: 1200, mismatched_files: 0, missing_files: 0, items } });
  render(<IntegrityRecheckModal {...props()} />);
  await screen.findByText('The first 500 of 1200 files are shown. Filter to see others.');
  expect(document.querySelectorAll('.fs-recheck-row')).toHaveLength(500);
  fireEvent.change(screen.getByPlaceholderText('Filter files...'), { target: { value: 'f1199' } });
  expect(screen.getByText('f1199.txt')).toBeTruthy();
  expect(screen.queryByText(/files are shown/)).toBeNull();
});
