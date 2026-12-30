// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@testing-library/react';
import PermissionsModal from '../components/PermissionsModal.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it('the permission controls sit inside the dialog body padding, between header and footer', () => {
  render(<PermissionsModal isOpen onClose={vi.fn()} remotePath="/srv/README.md" entryName="README.md" isDir initialPermissions={0o644} onPermissionsUpdated={vi.fn()} />);
  const body = document.querySelector('.fs-modal-body');
  expect(body).not.toBeNull();
  expect(body.contains(screen.getByRole('table'))).toBe(true);
  for (const text of ['Number (755)', 'Change owner or group', 'File times', 'Apply to everything inside']) {
    expect(body.contains(screen.getByText(text)), text).toBe(true);
  }
  expect(body.contains(screen.getByText('Apply changes'))).toBe(false);
  // the body's gap spaces the sections; no section adds its own bottom margin on top of it
  [...body.children].forEach((section) => expect(section.style.marginBottom, section.textContent.slice(0, 30)).toBe(''));
});

it('Cancel in the Permissions and Batch rename dialogs takes the secondary (chrome) look, not the browser default', () => {
  render(<PermissionsModal isOpen onClose={vi.fn()} remotePath="/srv/README.md" entryName="README.md" initialPermissions={0o644} onPermissionsUpdated={vi.fn()} />);
  const cancel = screen.getByRole('button', { name: 'Cancel' });
  expect(cancel.className).toContain('fs-chrome-btn');
  const batch = readFileSync(join(SRC, 'components/BatchRenameModal.jsx'), 'utf8');
  expect(batch).toContain('<Button variant="chrome" onClick={onClose} disabled={isExecuting}>');
});
