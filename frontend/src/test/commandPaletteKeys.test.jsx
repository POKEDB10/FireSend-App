// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import CommandPaletteModal from '../components/CommandPaletteModal.jsx';

afterEach(() => { cleanup(); delete Element.prototype.scrollIntoView; });

it('the arrow keys keep the marked command in view, and the list moving under the mouse does not change it', () => {
  const shown = [];
  Element.prototype.scrollIntoView = function scrollIntoView() { shown.push(this.textContent); };
  const onNavigateRemote = vi.fn();
  render(<CommandPaletteModal isOpen onClose={vi.fn()} profiles={[]} onNavigateRemote={onNavigateRemote} />);
  const field = screen.getByRole('textbox');
  fireEvent.keyDown(field, { key: 'ArrowUp' });
  expect(shown.at(-1)).toContain('/var/www');
  fireEvent.mouseEnter(screen.getByText('Show the tour').closest('button'));
  fireEvent.mouseOver(screen.getByText('Show the tour'));
  fireEvent.keyDown(field, { key: 'Enter' });
  expect(onNavigateRemote).toHaveBeenCalledWith('/var/www');
});

it('moving the mouse over a command marks it', () => {
  const onNavigateRemote = vi.fn();
  render(<CommandPaletteModal isOpen onClose={vi.fn()} profiles={[]} onNavigateRemote={onNavigateRemote} />);
  fireEvent.mouseMove(screen.getByText('Go to remote: /etc'));
  fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' });
  expect(onNavigateRemote).toHaveBeenCalledWith('/etc');
});
