// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import BatchRenameModal from '../components/BatchRenameModal.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it('primary actions in the URL upload, folder form, batch rename and permissions use the one primary look', () => {
  const sites = {
    'components/RemoteUrlUploadModal.jsx': /variant="btn" tone="primary"/,
    'components/ProfilePicker.jsx': /variant="btn" tone="primary"/,
    'components/BatchRenameModal.jsx': /variant="btn-bare" tone="primary"/,
    'components/PermissionsModal.jsx': /variant="btn-bare" tone="primary"/,
  };
  for (const [file, old] of Object.entries(sites)) {
    const src = read(file);
    expect(src, file).not.toMatch(old);
    expect(src, file).toMatch(/variant="chrome" active/);
  }
});

it('the batch rename primary button has the primary look and turns on once a rename applies', () => {
  const files = [{ name: 'READ_ME.txt', path: '/READ_ME.txt', type: 'file' }];
  render(<BatchRenameModal isOpen onClose={vi.fn()} files={files} parentPath="/" />);
  const rename = screen.getByRole('button', { name: 'Rename 0 files' });
  expect(rename.className).toContain('fs-chrome-btn');
  expect(rename.className).toContain('fs-chrome-btn--active');
  expect(rename.disabled).toBe(true);
  fireEvent.change(screen.getByPlaceholderText('e.g. old_text'), { target: { value: 'READ' } });
  expect(screen.getByRole('button', { name: 'Rename 1 file' }).disabled).toBe(false);
});
