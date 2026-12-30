// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { useState } from 'react';
import { afterEach, expect, it } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { DialogProvider, useDialogs } from '../dialogs/DialogProvider.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
afterEach(cleanup);

function Asker({ options }) {
  const dialogs = useDialogs();
  const [answer, setAnswer] = useState('');
  return (
    <>
      <button onClick={async () => setAnswer(`got:${await dialogs.confirm(options)}`)}>Ask</button>
      <output>{answer}</output>
    </>
  );
}

const open = async (options) => {
  render(<DialogProvider><Asker options={options} /></DialogProvider>);
  fireEvent.click(screen.getByText('Ask'));
  await screen.findByRole('dialog');
};

it('a dialog Cancel is the secondary look, its Confirm the primary look, and both still answer', async () => {
  await open({ title: 'Overwrite', message: 'Replace it?', confirmLabel: 'Replace' });
  const cancel = screen.getByRole('button', { name: 'Cancel' });
  const confirm = screen.getByRole('button', { name: 'Replace' });
  expect(cancel.className).toBe('fs-chrome-btn');
  expect(cancel.getAttribute('style')).toBeNull();
  expect(confirm.className).toBe('fs-chrome-btn fs-chrome-btn--active');
  expect(confirm.getAttribute('style')).toBeNull();
  fireEvent.click(cancel);
  expect(await screen.findByText('got:false')).toBeTruthy();
});

it('a danger dialog confirms with the destructive look', async () => {
  await open({ title: 'Delete File', message: 'Delete app.js?', tone: 'danger', confirmLabel: 'Delete' });
  const del = screen.getByRole('button', { name: 'Delete' });
  expect(del.className).toBe('fs-chrome-btn fs-chrome-btn--danger');
  fireEvent.click(del);
  expect(await screen.findByText('got:true')).toBeTruthy();
});

it('the dialog-only button look is gone', () => {
  expect(readFileSync(join(SRC, 'components/ui/buttonVariants.js'), 'utf8')).not.toMatch(/fs-modal-btn/);
  expect(readFileSync(join(SRC, 'index.css'), 'utf8')).not.toMatch(/\.fs-modal-btn/);
});
