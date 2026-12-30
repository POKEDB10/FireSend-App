// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { act, cleanup, render } from '@testing-library/react';
import WorkbenchShell from '../components/shell/WorkbenchShell.jsx';
import { writeSettingsMode } from '../services/settingsMode.js';
import { LayoutProvider } from '../stores/layoutStore.jsx';

vi.mock('../components/shell/LocalPane.jsx', () => ({ default: () => null }));
vi.mock('../components/shell/RemotePane.jsx', () => ({ default: () => null }));
vi.mock('../components/shell/Sidebar.jsx', () => ({ default: () => null }));
vi.mock('../components/shell/BottomDock.jsx', () => ({ default: () => null }));
afterEach(cleanup);

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (f) => readFileSync(join(SRC, f), 'utf8');
const css = read('index.css').replace(/\/\*[\s\S]*?\*\//g, '');

function rule(sel) {
  const m = css.match(new RegExp(`(^|\\n)${sel.replace(/[.]/g, '\\.')}\\s*\\{([^}]*)\\}`));
  return m ? m[2] : '';
}

it('pane and dock labels are not forced to tracked capitals', () => {
  for (const sel of ['.fs-directory-tree__header', '.fs-pane-status', '.fs-activity-card', '.fs-delete-state']) {
    const body = rule(sel);
    expect(body, sel).not.toBe('');
    expect(body, sel).not.toMatch(/text-transform:\s*uppercase/);
    expect(body, sel).not.toMatch(/letter-spacing/);
  }
});

it('pane, dock and sidebar label texts are sentence case in the source', () => {
  const dock = read('components/shell/BottomDock.jsx');
  for (const caps of ["'UPLOAD FOLDER'", "'DOWNLOAD FOLDER'", "'UPLOAD'", "'DOWNLOAD'", "'IDLE'", "'DELETE'"]) {
    expect(dock, caps).not.toContain(caps);
  }
  expect(dock).toContain("return 'Upload'");
  expect(dock).toContain("return 'Download'");
  expect(dock).toContain('>Delete</span>');
  expect(read('components/shell/LocalPane.jsx')).toContain('title="Local folders"');
  expect(read('components/shell/RemotePane.jsx')).toContain('title="Server folders"');
  const sidebar = read('components/ConnectionSidebar.jsx');
  expect(sidebar).not.toMatch(/>\s*(?:SAVED )?SERVERS\s*</);
  expect(sidebar).toMatch(/>\s*Saved servers\s*</);
  for (const f of ['components/shell/WorkbenchShell.jsx', 'components/shell/ActivityTab.jsx', 'components/LocalBrowser.jsx']) {
    expect(read(f), f).not.toMatch(/textTransform:\s*'uppercase'/);
  }
});

it('the status bar has no operation badge that repeats the status text', () => {
  expect(read('components/shell/BottomDock.jsx')).not.toContain('fs-status-op-badge');
  expect(css).not.toContain('.fs-status-op-badge');
});

it('hiding the sidebar leaves one column for the work area', () => {
  localStorage.setItem('firesend.settings.mode.v1', 'advanced');
  const { container } = render(<LayoutProvider><WorkbenchShell client={{}} profiles={[]} transfers={[]} /></LayoutProvider>);
  const shell = container.querySelector('.fs-workbench-shell');
  expect(shell.style.gridTemplateColumns).toBe('var(--fs-sidebar-width) var(--fs-splitter-size) minmax(0, 1fr)');
  act(() => writeSettingsMode('simple'));
  expect(shell.style.gridTemplateColumns).toBe('minmax(0, 1fr)');
  localStorage.clear();
});
