// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import BookmarksBar from '../components/BookmarksBar.jsx';
import { desktopClient } from '../client/desktopClient.js';

beforeEach(() => {
  localStorage.clear();
  vi.spyOn(desktopClient.settings, 'get').mockResolvedValue({ bookmarksJson: null });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it.each([
  ['C:\\work\\photos', 'photos'],
  ['C:\\work\\photos\\', 'photos'],
  ['/srv/www/', 'www'],
  ['/', '/'],
])('Pin on %s suggests %s as the label', (currentPath, label) => {
  render(<BookmarksBar isRemote={false} currentPath={currentPath} />);
  fireEvent.click(screen.getByRole('button', { name: 'Pin this folder' }));
  expect(screen.getByPlaceholderText('Bookmark label').value).toBe(label);
});
