// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import BookmarksBar from '../components/BookmarksBar.jsx';
import { desktopClient } from '../client/desktopClient.js';

beforeEach(() => {
  localStorage.clear();
  vi.spyOn(desktopClient.settings, 'get').mockResolvedValue({ bookmarksJson: null });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

// Like the pins and the Pin button, the label form must not shrink: in a full bar it was squeezed to about 14 px.
it('the Pin label form keeps its width in a full bar, like the pins and the Pin button', () => {
  render(<BookmarksBar isRemote={false} currentPath="C:\\work\\photos" />);
  const pinButton = screen.getByRole('button', { name: 'Pin this folder' });
  const css = readFileSync(join(dirname(fileURLToPath(import.meta.url)), '../index.css'), 'utf8');
  expect(css).toMatch(/\.fs-bookmarks-bar > \* \{[^}]*flex-shrink:\s*0;/);
  expect(pinButton.matches('.fs-bookmarks-bar > *')).toBe(true);
  fireEvent.click(pinButton);
  const form = screen.getByPlaceholderText('Bookmark label').closest('form');
  expect(form.matches('.fs-bookmarks-bar > *')).toBe(true);
});
