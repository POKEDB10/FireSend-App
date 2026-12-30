// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterAll, afterEach, beforeAll, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render } from '@testing-library/react';
import BottomDock from '../components/shell/BottomDock.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
// jsdom has no layout: every element reports a 240 px tall viewport, so the 24 px log rows fill 10 slots.
const KEYS = ['offsetHeight', 'clientHeight'];
const saved = KEYS.map((key) => [key, Object.getOwnPropertyDescriptor(HTMLElement.prototype, key)]);
beforeAll(() => { for (const key of KEYS) Object.defineProperty(HTMLElement.prototype, key, { configurable: true, get: () => 240 }); });
// clientHeight lives on Element.prototype, so drop the override instead of restoring a descriptor that is not there.
afterAll(() => { for (const [key, d] of saved) { if (d) Object.defineProperty(HTMLElement.prototype, key, d); else delete HTMLElement.prototype[key]; } });
afterEach(cleanup);

const entries = Array.from({ length: 500 }, (_, i) => ({ id: i, when: 0, type: 'info', message: `entry ${i}` }));
const shown = (container) => [...container.querySelectorAll('.fs-virtual-list__item')].map((el) => el.textContent.match(/entry (\d+)/)[1]).map(Number);

it('the dock list mounts only the rows in view plus 12 on each side, and follows the scroll', () => {
  const { container } = render(<BottomDock creds={null} transfers={[]} completedTransfers={[]} logEntries={entries} activeDockTab="log" onSetActiveDockTab={vi.fn()} />);
  const list = container.querySelector('.fs-virtual-list');
  expect(list.querySelector('.fs-virtual-list__spacer').style.height).toBe('12000px');
  let rows = shown(container);
  expect(rows[0]).toBe(0);
  expect(rows.at(-1)).toBe(21);
  list.scrollTop = 2400;
  fireEvent.scroll(list);
  rows = shown(container);
  expect(rows[0]).toBe(88);
  expect(rows.at(-1)).toBe(121);
  expect(container.querySelector('.fs-virtual-list__item').style.transform).toBe('translateY(2112px)');
});

it('scrolled past the end (the list got shorter), the dock list still shows its last rows', () => {
  const { container } = render(<BottomDock creds={null} transfers={[]} completedTransfers={[]} logEntries={entries} activeDockTab="log" onSetActiveDockTab={vi.fn()} />);
  const list = container.querySelector('.fs-virtual-list');
  list.scrollTop = 24000;
  fireEvent.scroll(list);
  const rows = shown(container);
  expect(rows[0]).toBe(478);
  expect(rows.at(-1)).toBe(499);
});

it('the dock list does not use TanStack Virtual (the React Compiler cannot memoize useVirtualizer)', () => {
  expect(readFileSync(join(SRC, 'components/shell/BottomDock.jsx'), 'utf8')).not.toContain('@tanstack/react-virtual');
});
