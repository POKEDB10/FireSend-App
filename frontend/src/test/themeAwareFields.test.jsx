// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { useState } from 'react';
import { afterEach, expect, it } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { DialogProvider, useDialogs } from '../dialogs/DialogProvider.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');
afterEach(cleanup);

it('batch rename and permissions fields use the theme-aware field look, not fixed dark colours', () => {
  for (const [f, n] of [['components/BatchRenameModal.jsx', 8], ['components/PermissionsModal.jsx', 3]]) {
    const src = read(f);
    expect(src, f).not.toMatch(/background: '#111'/);
    expect((src.match(/<Input\s+variant="input"/g) || []).length, f).toBe(n);
  }
});

function Asker() {
  const dialogs = useDialogs();
  const [answer, setAnswer] = useState('');
  return (
    <>
      <button onClick={async () => setAnswer(`got:${await dialogs.prompt({ title: 'New Folder', placeholder: 'Folder name' })}`)}>Ask</button>
      <output>{answer}</output>
    </>
  );
}

it('the prompt dialog field has the field look and still returns what was typed', async () => {
  render(<DialogProvider><Asker /></DialogProvider>);
  fireEvent.click(screen.getByText('Ask'));
  const field = await screen.findByPlaceholderText('Folder name');
  expect(field.className).toBe('fs-input');
  expect(field.getAttribute('style')).toBeNull();
  fireEvent.change(field, { target: { value: 'reports' } });
  fireEvent.click(screen.getByRole('button', { name: 'Confirm' }));
  expect(await screen.findByText('got:reports')).toBeTruthy();
});
