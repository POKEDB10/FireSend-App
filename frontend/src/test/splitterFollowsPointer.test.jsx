// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { cleanup, fireEvent, render } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import Splitter from '../components/shell/Splitter.jsx';
import { LayoutProvider, useLayout } from '../stores/layoutStore.jsx';

afterEach(() => { cleanup(); vi.useRealTimers(); vi.restoreAllMocks(); });

const css = readFileSync('src/index.css', 'utf8');
const cssVar = (name) => document.documentElement.style.getPropertyValue(name);

function sizes(map) {
  vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function rect() {
    return { width: 0, height: 0, ...map[this.id] };
  });
  Element.prototype.setPointerCapture = () => {};
}

const drawn = vi.fn();
function Dock({ onSaved }) {
  drawn();
  const { layout, validate, dragLayout, endDrag } = useLayout();
  return (
    <div id="room">
      <button type="button" onClick={() => validate(1600, 1000, 50, true)}>fit</button>
      <Splitter axis="y" sizes="next" onResize={(px) => dragLayout({ bottomDockHeight: px })} onEnd={() => { endDrag(); onSaved?.(); }} />
      <div id="dock">{layout.bottomDockHeight}</div>
    </div>
  );
}

// Each step was added to the size the page had last drawn: steps that came in between were lost.
it('a bar stays under the pointer however many moves come before the page draws', () => {
  sizes({ room: { height: 900 }, dock: { height: 240 } });
  const onPersist = vi.fn();
  const { container, getByText } = render(<LayoutProvider initialLayout={{}} onPersist={onPersist}><Dock /></LayoutProvider>);
  fireEvent.click(getByText('fit'));
  const bar = container.querySelector('.fs-splitter');
  fireEvent.pointerDown(bar, { button: 0, clientY: 700 });
  const before = drawn.mock.calls.length;
  for (let y = 699; y >= 500; y -= 1) fireEvent.pointerMove(bar, { clientY: y });
  expect(cssVar('--fs-dock-height')).toBe('440px');
  expect(drawn.mock.calls.length, 'moving draws no list again').toBe(before);

  // Past the end and back: the bar waits for the pointer instead of moving with it at once.
  fireEvent.pointerMove(bar, { clientY: -500 });
  expect(cssVar('--fs-dock-height')).toBe('620px');
  fireEvent.pointerMove(bar, { clientY: 600 });
  expect(cssVar('--fs-dock-height')).toBe('340px');

  fireEvent(bar, new Event('lostpointercapture'));
  expect(container.querySelector('#dock').textContent).toBe('340');
  expect(onPersist).toHaveBeenCalledWith({ bottomDockHeight: 340 });
  fireEvent.pointerMove(bar, { clientY: 100 });
  expect(cssVar('--fs-dock-height'), 'nothing moves after the release').toBe('340px');
});

it('the region before the bar grows with the pointer and is told the room it shares', () => {
  sizes({ row: { width: 1000 }, left: { width: 400 } });
  const onResize = vi.fn();
  const { container } = render(<div id="row"><div id="left" /><Splitter axis="x" onResize={onResize} onEnd={() => {}} /><div /></div>);
  const bar = container.querySelector('.fs-splitter');
  fireEvent.pointerDown(bar, { button: 0, clientX: 400 });
  fireEvent.pointerMove(bar, { clientX: 455 });
  expect(onResize).toHaveBeenLastCalledWith(455, 1000);
});

it('a closed bottom area is one line with nothing to drag', () => {
  expect(css).toMatch(/\.fs-bottom-dock--closed \{ height: auto; min-height: 0;/);
  expect(css).toMatch(/\.fs-splitter:has\(\+ \.fs-bottom-dock--closed\) \{ display: none; \}/);
});

it('the arrow keys move a bar, too, and it says where it stands', () => {
  sizes({ room: { height: 900 }, dock: { height: 240 } });
  const onPersist = vi.fn();
  const { getByText, getByRole } = render(<LayoutProvider initialLayout={{}} onPersist={onPersist}><Dock /></LayoutProvider>);
  fireEvent.click(getByText('fit'));
  const bar = getByRole('separator');
  fireEvent.focus(bar);
  expect(bar.getAttribute('aria-valuenow')).toBe('27');
  fireEvent.keyDown(bar, { key: 'ArrowUp' });
  expect(onPersist).toHaveBeenLastCalledWith({ bottomDockHeight: 256 });
  fireEvent.keyDown(bar, { key: 'ArrowLeft' });
  expect(onPersist).toHaveBeenCalledTimes(1);
});

it('what a changed window stores later is the size of that moment, not the one before a drag', () => {
  vi.useFakeTimers();
  sizes({ room: { height: 900 }, dock: { height: 240 } });
  const onPersist = vi.fn();
  const { container, getByText } = render(<LayoutProvider initialLayout={{}} onPersist={onPersist}><Dock /></LayoutProvider>);
  fireEvent.click(getByText('fit'));
  const bar = container.querySelector('.fs-splitter');
  vi.advanceTimersByTime(100);
  fireEvent.pointerDown(bar, { button: 0, clientY: 700 });
  fireEvent.pointerMove(bar, { clientY: 600 });
  fireEvent(bar, new Event('lostpointercapture'));
  vi.advanceTimersByTime(1000);
  vi.useRealTimers();
  expect(onPersist.mock.lastCall[0].bottomDockHeight).toBe(340);
  expect(onPersist).toHaveBeenCalledTimes(2);
});

it('what is hidden is not shown, whatever its class says', () => {
  const style = document.head.appendChild(document.createElement('style'));
  style.textContent = css.match(/\[hidden\] \{[^}]*\}\s+\.fs-pane-row \{[^}]*\}/)[0];
  const row = document.body.appendChild(document.createElement('div'));
  row.className = 'fs-pane-row';
  expect(getComputedStyle(row).display).toBe('flex');
  row.hidden = true;
  expect(getComputedStyle(row).display).toBe('none');
  style.remove();
  row.remove();
});
