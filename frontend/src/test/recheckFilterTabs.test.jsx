// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
import { invoke } from '@tauri-apps/api/core';
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
import IntegrityRecheckModal from '../components/IntegrityRecheckModal.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
// Real shape: ApiResponse<RecheckSummary> (src-tauri/src/recheck.rs, snake_case fields), via a direct invoke.
const item = (rel, status, size, remoteSize) => ({
  relative_path: rel, local_path: `C:\\work\\${rel}`, remote_path: `/srv/${rel}`,
  local_size: size, remote_size: remoteSize, status, local_hash: null, remote_hash: null, detail: null,
});
const SUMMARY = {
  total_files: 2, matched_files: 1, mismatched_files: 1, missing_files: 0,
  verification_mode: 'sha256_cryptographic', exec_enabled: true,
  items: [item('README.md', 'matched', 10, 10), item('app.js', 'mismatch', 20, 21)],
};

beforeEach(() => { invoke.mockReset(); invoke.mockResolvedValue({ ok: true, data: SUMMARY, error: null, code: null }); });
afterEach(cleanup);

it('the recheck filter tabs use the dock tab look and show which filter is active', async () => {
  render(<IntegrityRecheckModal open onClose={vi.fn()} onRepairFiles={vi.fn()} profileId="p1" localPath="C:\work" remotePath="/srv" />);
  await screen.findByText('app.js');
  const all = screen.getByRole('tab', { name: 'All (2)' });
  const damaged = screen.getByRole('tab', { name: 'Damaged (1)' });
  expect(all.className).toBe('fs-chrome-btn fs-chrome-btn--active');
  expect(damaged.className).toBe('fs-chrome-btn');
  fireEvent.click(damaged);
  expect(screen.queryByText('README.md')).toBeNull();
  expect(damaged.className).toBe('fs-chrome-btn fs-chrome-btn--active');
  expect(all.className).toBe('fs-chrome-btn');
});

it('the filter tabs wrap in a row with a 4px gap', () => {
  const css = readFileSync(join(SRC, 'index.css'), 'utf8');
  const body = css.match(/(^|\n)\.fs-modal-tabs \{([^}]*)\}/)[2];
  expect(body).toMatch(/display:\s*flex;/);
  expect(body).toMatch(/flex-wrap:\s*wrap;/);
  expect(body).toMatch(/gap:\s*4px;/);
});
