// @vitest-environment jsdom
import { useState } from 'react';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import Tour, { TOUR_STEPS } from '../components/onboarding/Tour.jsx';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';

const DONE_KEY = 'firesend.tour.done.v1';

afterEach(() => {
  cleanup();
  localStorage.removeItem(DONE_KEY);
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function setup({ missing, hidden } = {}) {
  const onClose = vi.fn();
  const measure = vi.fn(() => new DOMRect(12, 40, 160, 240));
  function TestTour() {
    const [open, setOpen] = useState(true);
    return (
      <>
        {TOUR_STEPS.filter(({ anchor }) => anchor !== missing).map(({ anchor }) => (
          <div key={anchor} data-tour={anchor} ref={(node) => {
            if (node) node.getBoundingClientRect = anchor === hidden ? () => new DOMRect() : measure;
          }} />
        ))}
        <Tour open={open} onClose={() => {
          onClose();
          setOpen(false);
        }} />
      </>
    );
  }
  render(<TestTour />);
  return { onClose, measure };
}

const clickButton = (name) => fireEvent.click(screen.getByRole('button', { name }));
const press = (key) => fireEvent.keyDown(document.activeElement, { key });

function expectStep(name, count) {
  const dialog = screen.getByRole('dialog', { name });
  expect(dialog.getAttribute('aria-modal')).toBe('true');
  expect(document.activeElement).toBe(dialog);
  expect(screen.getByText(count)).toBeTruthy();
}

it('navigates by button and arrow key, focuses each labelled dialog, and saves completion', () => {
  const { onClose } = setup();
  expectStep('Your servers', '1 of 6');
  expect(screen.queryByRole('button', { name: 'Back' })).toBeNull();
  press('Tab');
  expect(document.activeElement).toBe(screen.getByRole('button', { name: 'End tour' }));
  clickButton('Next');
  expectStep('This computer', '2 of 6');
  press('ArrowRight');
  expectStep('The server', '3 of 6');
  clickButton('Back');
  expectStep('This computer', '2 of 6');
  press('ArrowLeft');
  expectStep('Your servers', '1 of 6');
  for (const [name, count] of [
    ['This computer', '2 of 6'],
    ['The server', '3 of 6'],
    ['Transfers', '4 of 6'],
    ['Settings and stats', '5 of 6'],
    ['Quick actions', '6 of 6'],
  ]) {
    clickButton('Next');
    expectStep(name, count);
  }
  clickButton('Done');
  expect(onClose).toHaveBeenCalledTimes(1);
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(localStorage.getItem(DONE_KEY)).toBe('1');
});

it.each([{ missing: 'remote-pane' }, { hidden: 'remote-pane' }])('skips an unavailable anchor (%j)', (options) => {
  setup(options);
  expectStep('Your servers', '1 of 5');
  clickButton('Next');
  clickButton('Next');
  expectStep('Transfers', '3 of 5');
});

it.each(['Escape', 'End tour'])('ends through %s and ignores clicks on the dim layer', (method) => {
  const { onClose } = setup();
  fireEvent.click(document.querySelector('.fs-tour-layer'));
  expect(onClose).not.toHaveBeenCalled();
  if (method === 'Escape') press(method);
  else clickButton(method);
  expect(onClose).toHaveBeenCalledTimes(1);
  expect(localStorage.getItem(DONE_KEY)).toBe('1');
});

it('moves the spotlight on window resize and observed target resize', () => {
  let notifyResize;
  const observe = vi.fn();
  const disconnect = vi.fn();
  vi.stubGlobal('ResizeObserver', class {
    constructor(callback) { notifyResize = callback; }
    observe = observe;
    disconnect = disconnect;
  });
  const { measure } = setup();
  const spotlight = document.querySelector('.fs-tour-spotlight');
  expect(observe).toHaveBeenCalledWith(document.querySelector('[data-tour="servers-sidebar"]'));
  expect(spotlight.style.left).toBe('6px');
  measure.mockReturnValue(new DOMRect(24, 40, 160, 240));
  fireEvent(window, new Event('resize'));
  expect(spotlight.style.left).toBe('18px');
  measure.mockReturnValue(new DOMRect(24, 40, 200, 240));
  act(() => notifyResize());
  expect(spotlight.style.width).toBe('212px');
  cleanup();
  expect(disconnect).toHaveBeenCalledTimes(1);
});

it('launches the tour from the Settings', () => {
  const dispatch = vi.spyOn(window, 'dispatchEvent');
  render(<AdvancedSettings settings={{}} transferSettings={{}} />);
  clickButton('Show the tour');
  expect(dispatch).toHaveBeenCalledWith(expect.objectContaining({ type: 'firesend:tour' }));
});
