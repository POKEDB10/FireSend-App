// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { useState } from 'react';
import { afterEach, expect, it } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { handleTabListKeyDown } from '../utils/tabKeys.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');
afterEach(cleanup);

function Row() {
  const [active, setActive] = useState('queue');
  return (
    <div role="tablist" aria-label="Dock" onKeyDown={handleTabListKeyDown}>
      {['queue', 'failed', 'log'].map((id) => (
        <button key={id} type="button" role="tab" aria-selected={active === id} tabIndex={active === id ? 0 : -1} onClick={() => setActive(id)}>{id}</button>
      ))}
    </div>
  );
}

it('arrow keys, Home and End move between tabs, select them, and keep only the selected tab in the Tab order', () => {
  render(<Row />);
  const tab = (name) => screen.getByRole('tab', { name });
  tab('queue').focus();
  fireEvent.keyDown(document.activeElement, { key: 'ArrowRight' });
  expect(document.activeElement).toBe(tab('failed'));
  expect(tab('failed').getAttribute('aria-selected')).toBe('true');
  expect(tab('queue').tabIndex).toBe(-1);
  fireEvent.keyDown(document.activeElement, { key: 'End' });
  expect(tab('log').getAttribute('aria-selected')).toBe('true');
  fireEvent.keyDown(document.activeElement, { key: 'ArrowRight' });
  expect(tab('queue').getAttribute('aria-selected')).toBe('true');
  fireEvent.keyDown(document.activeElement, { key: 'ArrowLeft' });
  expect(tab('log').getAttribute('aria-selected')).toBe('true');
  fireEvent.keyDown(document.activeElement, { key: 'Home' });
  expect(tab('queue').getAttribute('aria-selected')).toBe('true');
  expect(tab('queue').tabIndex).toBe(0);
});

it('the dock, recheck and sync review tab rows are tablists of tabs; the two navigations mark the current page', () => {
  const dock = read('components/shell/BottomDock.jsx');
  expect(dock).toContain('<div className="fs-activity-drawer__tabs" role="tablist" aria-label="Dock" onKeyDown={handleTabListKeyDown}>');
  expect(dock).toContain('role="tab" aria-selected={activeTab === tab} tabIndex={activeTab === tab ? 0 : -1}');
  const recheck = read('components/IntegrityRecheckModal.jsx');
  expect(recheck).toContain('<div className="fs-modal-tabs" role="tablist" aria-label="Show" onKeyDown={handleTabListKeyDown}>');
  expect((recheck.match(/role="tab" aria-selected=\{filter === '\w+'\} tabIndex=\{filter === '\w+' \? 0 : -1\}/g) || []).length).toBe(4);
  const sync = read('components/SyncReviewModal.jsx');
  expect(sync).toContain('<div role="tablist" aria-label="Show" className="fs-modal-tabs" onKeyDown={handleTabListKeyDown}');
  expect(sync).toContain('role="tab" active={activeFilter === tab.id} aria-selected={activeFilter === tab.id} tabIndex={activeFilter === tab.id ? 0 : -1}');
  expect(read('components/shell/TopChrome.jsx')).toContain("aria-current={activeView === id ? 'page' : undefined}");
  expect(read('pages/settings/AdvancedSettings.jsx')).toContain("aria-current={!query && activeSection === item.id ? 'page' : undefined}");
});
