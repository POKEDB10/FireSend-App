// @vitest-environment jsdom
import { afterEach, expect, it } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { focusFirstMenuItem, handleMenuKeyDown } from '../utils/menuKeys.js';

afterEach(cleanup);

function Menu({ tick }) {
  // Inline ref, as in FileBrowser / LocalBrowser: a new function on every render.
  return (
    <div role="menu" data-tick={tick} ref={(el) => { focusFirstMenuItem(el); }} onKeyDown={handleMenuKeyDown}>
      <button type="button" role="menuitem">Open</button>
      <button type="button" role="menuitem">Rename</button>
      <button type="button" role="menuitem">Delete</button>
    </div>
  );
}

it('a re-render while the menu is open keeps focus on the item the user moved to', () => {
  const { rerender } = render(<Menu tick={0} />);
  expect(document.activeElement.textContent).toBe('Open');
  fireEvent.keyDown(document.activeElement, { key: 'ArrowDown' });
  fireEvent.keyDown(document.activeElement, { key: 'ArrowDown' });
  expect(document.activeElement.textContent).toBe('Delete');
  rerender(<Menu tick={1} />);
  rerender(<Menu tick={2} />);
  expect(screen.getByRole('menu').dataset.tick).toBe('2');
  expect(document.activeElement.textContent).toBe('Delete');
});
