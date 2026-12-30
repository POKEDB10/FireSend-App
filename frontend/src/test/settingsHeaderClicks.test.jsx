// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { SettingsHeader } from '../pages/settings/SettingsHeader.jsx';

afterEach(cleanup);

function setup(props = {}) {
  const cb = { onModeChange: vi.fn(), onSearchChange: vi.fn(), onBack: vi.fn() };
  const view = (extra) => <SettingsHeader {...cb} {...props} {...extra} />;
  const { rerender } = render(view());
  return { cb, rerender: (extra) => rerender(view(extra)) };
}

it('the Simple and Advanced switch marks the open mode, changes mode and keeps search available', () => {
  const { cb, rerender } = setup();
  const simple = screen.getByRole('radio', { name: 'Simple' });
  const advanced = screen.getByRole('radio', { name: 'Advanced' });
  expect(simple.getAttribute('aria-checked')).toBe('true');
  expect(advanced.getAttribute('aria-checked')).toBe('false');
  expect(screen.getByRole('textbox', { name: 'Search settings' }).placeholder).toBe('Search settings');
  fireEvent.click(advanced);
  expect(cb.onModeChange).toHaveBeenLastCalledWith('advanced');
  rerender({ mode: 'advanced' });
  expect(screen.getByRole('radio', { name: 'Advanced' }).getAttribute('aria-checked')).toBe('true');
  expect(screen.getByRole('textbox', { name: 'Search settings' }).placeholder).toBe('Search settings');
  fireEvent.click(screen.getByRole('radio', { name: 'Simple' }));
  expect(cb.onModeChange).toHaveBeenLastCalledWith('simple');
});

it('typing in the search box reports the text; Clear search shows only when there is text and empties it', () => {
  const { cb, rerender } = setup();
  expect(screen.queryByRole('button', { name: 'Clear search' })).toBeNull();
  fireEvent.change(screen.getByPlaceholderText('Search settings'), { target: { value: 'proxy' } });
  expect(cb.onSearchChange).toHaveBeenLastCalledWith('proxy');
  rerender({ searchQuery: 'proxy' });
  fireEvent.click(screen.getByRole('button', { name: 'Clear search' }));
  expect(cb.onSearchChange).toHaveBeenLastCalledWith('');
});

it('pressing / outside a field moves focus to the search box; inside a field it types normally', () => {
  render(<input aria-label="other" />);
  setup();
  const search = screen.getByPlaceholderText('Search settings');
  fireEvent.keyDown(window, { key: '/' });
  expect(document.activeElement).toBe(search);
  const other = screen.getByLabelText('other');
  other.focus();
  const event = new KeyboardEvent('keydown', { key: '/', bubbles: true, cancelable: true });
  other.dispatchEvent(event);
  expect(document.activeElement).toBe(other);
  expect(event.defaultPrevented).toBe(false);
});

it('Close settings goes back, advertises Esc and only shows with a handler', () => {
  const { cb, rerender } = setup();
  const close = screen.getByRole('button', { name: 'Close settings' });
  expect(close.title).toBe('Close settings (Esc)');
  fireEvent.click(close);
  expect(cb.onBack).toHaveBeenCalledTimes(1);
  rerender({ onBack: undefined });
  expect(screen.queryByRole('button', { name: 'Close settings' })).toBeNull();
});

it('the save status shows Saving, Not saved yet or Saved, and nothing when idle', () => {
  const { rerender } = setup();
  expect(screen.queryByText(/Saving|Not saved yet|Saved/)).toBeNull();
  rerender({ saveStatus: 'saving' });
  expect(screen.getByText(/Saving\.\.\./)).toBeTruthy();
  rerender({ saveStatus: 'unsaved' });
  expect(screen.getByText(/Not saved yet/)).toBeTruthy();
  rerender({ saveStatus: 'saved' });
  expect(screen.getByText(/^\s*Saved$/)).toBeTruthy();
});
