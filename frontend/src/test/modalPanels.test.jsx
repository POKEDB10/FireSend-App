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

// [file, panels with the card look, panels with inline sizing]
const PANELS = [
  ['dialogs/DialogProvider.jsx', 1, 1],
  ['components/SyncReviewModal.jsx', 2, 1],
  ['components/ImportSshConfigModal.jsx', 1, 0],
  ['components/ProfilePicker.jsx', 2, 1], // the picker and its Move to panel
  ['components/RemoteEditorWorkspace.jsx', 1, 0], // the unsaved-changes prompt
];

// The style={{ ... }} object of every card <ModalPanel in a file (the editor window panel is not a dialog and keeps its own).
const panelStyles = (src) => [...src.matchAll(/<ModalPanel\s+variant="card"[^>]*?style=\{\{([\s\S]*?)\}\}/g)].map((m) => m[1]);

it('dialog panels use the one card look and no longer restyle themselves inline', () => {
  for (const [f, n, sized] of PANELS) {
    const src = read(f);
    expect((src.match(/<ModalPanel\s+variant="card"/g) || []).length, f).toBe(n);
    expect(panelStyles(src).length, f).toBe(sized);
    for (const style of panelStyles(src)) {
      expect(style, f).not.toMatch(/\b(background|borderRadius|boxShadow):/);
    }
  }
  expect(read('components/ui/modalVariants.js')).not.toMatch(/\bdialog:/);
});

function Asker() {
  const dialogs = useDialogs();
  const [answer, setAnswer] = useState('');
  return (
    <>
      <button onClick={async () => setAnswer(`got:${await dialogs.confirm({ title: 'Delete file', message: 'Delete app.js?', tone: 'danger', confirmLabel: 'Delete' })}`)}>Ask</button>
      <output>{answer}</output>
    </>
  );
}

it('the app dialog panel has the card look (danger tone too) and its buttons still answer', async () => {
  render(<DialogProvider><Asker /></DialogProvider>);
  fireEvent.click(screen.getByText('Ask'));
  const panel = await screen.findByRole('dialog');
  expect(panel.className).toBe('fs-modal-card fs-modal-panel');
  expect(panel.style.border).toBe('');
  expect(panel.style.boxShadow).toBe('');
  fireEvent.click(screen.getByRole('button', { name: 'Delete' }));
  expect(await screen.findByText('got:true')).toBeTruthy();
});
