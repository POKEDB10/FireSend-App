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

// [file, overlays with the overlay look, inline overlay colours left on purpose]
const DIALOG_OVERLAYS = [
  ['components/ImportSshConfigModal.jsx', 1, 0],
  ['components/ProfilePicker.jsx', 3, 0],
  ['components/RemoteEditorWorkspace.jsx', 1, 0], // the unsaved-changes prompt; the editor window is not a dialog
  ['components/SyncReviewModal.jsx', 2, 0], // includes delete confirmation
  ['dialogs/DialogProvider.jsx', 1, 0],
  ['components/CommandPaletteModal.jsx', 1, 0],
  ['components/IntegrityRecheckModal.jsx', 1, 0],
];

it('dialog overlays use the one overlay look and no longer restyle themselves inline', () => {
  for (const [f, n, raw] of DIALOG_OVERLAYS) {
    const src = read(f);
    expect((src.match(/<ModalOverlay\s+variant="overlay"/g) || []).length, f).toBe(n);
    expect((src.match(/background: [^\n]*var\(--fs-overlay-bg/g) || []).length, f).toBe(raw);
    expect(src, f).not.toMatch(/variant="(backdrop|ssh-import|sync-review)"/);
  }
  // The two class names the a11y audit finds overlays by stay on their overlays.
  expect(read('components/ImportSshConfigModal.jsx')).toMatch(/className="modal-backdrop"/);
  expect(read('components/SyncReviewModal.jsx')).toMatch(/className="fs-sync-review-modal-overlay"/);
  expect(read('index.css')).not.toMatch(/\.fs-modal-backdrop/);
});

function Asker() {
  const dialogs = useDialogs();
  const [answer, setAnswer] = useState('');
  return (
    <>
      <button onClick={async () => setAnswer(`got:${await dialogs.prompt({ title: 'Rename', placeholder: 'New name' })}`)}>Ask</button>
      <output>{answer}</output>
    </>
  );
}

it('the app dialog overlay has the overlay look, keeps its layer, and a click outside still cancels', async () => {
  render(<DialogProvider><Asker /></DialogProvider>);
  fireEvent.click(screen.getByText('Ask'));
  await screen.findByPlaceholderText('New name');
  const overlay = document.querySelector('.fs-modal-overlay');
  expect(overlay.className).toBe('fs-modal-overlay');
  expect(overlay.getAttribute('style')).toBe('z-index: 20000;');
  fireEvent.mouseDown(overlay);
  expect(await screen.findByText('got:null')).toBeTruthy();
});
