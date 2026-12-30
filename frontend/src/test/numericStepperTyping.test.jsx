// @vitest-environment jsdom
import { useState } from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { NumericStepper } from '../pages/settings/NumericStepper.jsx';

afterEach(cleanup);

function field(props) {
  const sent = vi.fn();
  function Setting() {
    const [value, setValue] = useState(6);
    return <NumericStepper value={value} onChange={(next) => { sent(next); setValue(next); }} min={1} max={64} ariaLabel="Files" {...props} />;
  }
  render(<Setting />);
  const input = screen.getByLabelText('Files');
  return { sent, input, type: (text) => fireEvent.change(input, { target: { value: text } }) };
}

it('an empty field stores nothing and gets its number back', () => {
  const { sent, input, type } = field();
  type('');
  expect(input.value).toBe('');
  expect(sent).not.toHaveBeenCalled();
  fireEvent.blur(input);
  expect(input.value).toBe('6');
});

it('a number that is too large or too small becomes the nearest one allowed, and is shown', () => {
  const { sent, input, type } = field();
  type('500');
  expect(sent).not.toHaveBeenCalled();
  expect(input.getAttribute('aria-invalid')).toBe('true');
  fireEvent.blur(input);
  expect(sent).toHaveBeenLastCalledWith(64);
  expect(input.value).toBe('64');
  type('0');
  fireEvent.blur(input);
  expect(sent).toHaveBeenLastCalledWith(1);
});

it('a fraction is rounded, except where the setting takes fractions', () => {
  const { sent, input, type } = field();
  type('2.6');
  fireEvent.blur(input);
  expect(sent.mock.calls).toEqual([[3]]);
  cleanup();
  const half = field({ step: 0.5 });
  half.type('2.5');
  expect(half.sent.mock.calls).toEqual([[2.5]]);
});

it('a number in range is stored while it is typed; + and - go on from it', () => {
  const { sent, input, type } = field();
  type('12');
  expect(sent).toHaveBeenLastCalledWith(12);
  fireEvent.blur(input);
  fireEvent.click(screen.getByLabelText('Increase by 1'));
  expect(sent).toHaveBeenLastCalledWith(13);
  expect(input.value).toBe('13');
});
