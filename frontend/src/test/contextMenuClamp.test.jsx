// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import * as geometry from '../utils/uiGeometry.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
afterEach(() => vi.restoreAllMocks());

it('a context menu taller than the estimate is pulled back inside the window with its measured size', () => {
  expect(typeof geometry.clampPanelToViewport).toBe('function');
  vi.spyOn(window, 'innerWidth', 'get').mockReturnValue(1280);
  vi.spyOn(window, 'innerHeight', 'get').mockReturnValue(720);
  const menu = document.createElement('div');
  menu.style.left = '900px';
  menu.style.top = '480px';
  // 1280x720 window: the menu opened at (900, 480) measures 390 x 600, so its bottom would be at 1080.
  menu.getBoundingClientRect = () => ({ left: 900, top: 480, width: 390, height: 600, right: 1290, bottom: 1080 });
  geometry.clampPanelToViewport(menu);
  expect(menu.style.top).toBe('112px'); // 720 - 600 - 8
  expect(menu.style.left).toBe('882px'); // 1280 - 390 - 8
  geometry.clampPanelToViewport(null); // unmount: no error
});

it('both file lists re-clamp their context menu once it is in the page, for every opening', () => {
  for (const f of ['components/FileBrowser.jsx', 'components/LocalBrowser.jsx']) {
    const src = readFileSync(join(SRC, f), 'utf8');
    expect(src, f).toMatch(/key=\{`\$\{contextMenu\.x\}:\$\{contextMenu\.y\}`\}\s+ref=\{\(el\) => \{ clampPanelToViewport\(el\); focusFirstMenuItem\(el\); \}\}\s+role="menu"\s+className="fs-context-menu"/);
  }
});
