// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import CrashBoundary from '../components/CrashBoundary.jsx';
import AppRecoveryBoundary from '../components/AppRecoveryBoundary.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
let fail = true;
function Flaky() {
  if (fail) throw new Error('list is not iterable');
  return <div>Pane content</div>;
}
beforeEach(() => { fail = true; vi.spyOn(console, 'error').mockImplementation(() => {}); });
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it('a crashed region names itself, says what Retry does, and Retry draws it again', () => {
  render(<CrashBoundary regionLabel="Remote file browser"><Flaky /></CrashBoundary>);
  expect(screen.getByText('Remote file browser could not be shown')).toBeTruthy();
  expect(screen.getByText('Retry draws it again. Transfers keep running.')).toBeTruthy();
  expect(screen.getByText('list is not iterable')).toBeTruthy();
  expect(document.body.textContent).not.toMatch(/Something went wrong/);
  fail = false;
  fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
  expect(screen.getByText('Pane content')).toBeTruthy();
});

it('the startup recovery screen says what failed and what each button does', () => {
  render(<AppRecoveryBoundary><Flaky /></AppRecoveryBoundary>);
  expect(screen.getByRole('heading', { name: 'FireSend could not start' })).toBeTruthy();
  expect(screen.getByText(/Retry starts it again\. Reset layout clears the column widths, panel positions and folder states stored on this computer, then restarts\. Themes, bookmarks and connections are kept\./)).toBeTruthy();
  expect(document.body.textContent).not.toMatch(/Something went wrong/);
  fail = false;
  fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
  expect(screen.getByText('Pane content')).toBeTruthy();
});

it('the pre-mount startup fallback has the same title', () => {
  const main = readFileSync(join(SRC, 'main.jsx'), 'utf8');
  expect(main).not.toContain('Something went wrong while starting FireSend');
  expect(main).toContain('>FireSend could not start</h1>');
});
