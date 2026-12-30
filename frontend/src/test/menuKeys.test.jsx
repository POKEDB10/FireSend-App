// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { focusFirstMenuItem, handleMenuKeyDown } from '../utils/menuKeys.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
afterEach(cleanup);

it('a menu focuses its first enabled item; arrows, Home and End move between enabled items and wrap', () => {
  render(
    <div role="menu" ref={focusFirstMenuItem} onKeyDown={handleMenuKeyDown}>
      <button type="button" role="menuitem" disabled>Open</button>
      <button type="button" role="menuitem">New folder</button>
      <button type="button" role="menuitem">Rename</button>
      <button type="button" role="menuitem" disabled>Copy to second server</button>
      <button type="button" role="menuitem">Delete</button>
    </div>,
  );
  const at = () => document.activeElement.textContent;
  expect(at()).toBe('New folder');
  fireEvent.keyDown(document.activeElement, { key: 'ArrowDown' });
  expect(at()).toBe('Rename');
  fireEvent.keyDown(document.activeElement, { key: 'ArrowDown' });
  expect(at()).toBe('Delete');
  fireEvent.keyDown(document.activeElement, { key: 'ArrowDown' });
  expect(at()).toBe('New folder');
  fireEvent.keyDown(document.activeElement, { key: 'ArrowUp' });
  expect(at()).toBe('Delete');
  fireEvent.keyDown(document.activeElement, { key: 'Home' });
  expect(at()).toBe('New folder');
  fireEvent.keyDown(document.activeElement, { key: 'End' });
  expect(at()).toBe('Delete');
  expect(screen.getAllByRole('menuitem')).toHaveLength(5);
});

it('both file-list context menus are menus of menu items with that keyboard, still clamped to the window', () => {
  for (const [f, count] of [['components/FileBrowser.jsx', 19], ['components/LocalBrowser.jsx', 10]]) {
    const src = readFileSync(join(SRC, f), 'utf8');
    expect(src, f).toMatch(/ref=\{\(el\) => \{ clampPanelToViewport\(el\); focusFirstMenuItem\(el\); \}\}\s+role="menu"\s+className="fs-context-menu"/);
    expect(src, f).toContain('onKeyDown={handleMenuKeyDown}');
    expect((src.match(/role="menuitem" className="fs-context-menu__item(?: fs-context-menu__item--group)?"/g) || []).length, f).toBe(count);
    expect((src.match(/className="fs-context-menu__item(?: fs-context-menu__item--group)?"/g) || []).length, f).toBe(count);
  }
});
