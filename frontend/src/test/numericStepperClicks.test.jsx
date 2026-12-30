// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { NumericStepper } from '../pages/settings/NumericStepper.jsx';

afterEach(cleanup);

function setup(props = {}) {
  const onChange = vi.fn();
  const view = (extra) => <NumericStepper value={4} onChange={onChange} min={1} max={8} step={1} ariaLabel="Parallel uploads" {...props} {...extra} />;
  const { rerender } = render(view());
  return { onChange, rerender: (extra) => rerender(view(extra)) };
}

it('the minus and plus buttons step the value by the step', () => {
  const { onChange } = setup();
  fireEvent.click(screen.getByRole('button', { name: 'Decrease by 1' }));
  expect(onChange).toHaveBeenLastCalledWith(3);
  fireEvent.click(screen.getByRole('button', { name: 'Increase by 1' }));
  expect(onChange).toHaveBeenLastCalledWith(5);
});

it('the buttons stop at min and max and turn off there', () => {
  const { onChange, rerender } = setup({ value: 1 });
  expect(screen.getByRole('button', { name: 'Decrease by 1' }).disabled).toBe(true);
  rerender({ value: 8 });
  expect(screen.getByRole('button', { name: 'Increase by 1' }).disabled).toBe(true);
  rerender({ value: 7.5 });
  fireEvent.click(screen.getByRole('button', { name: 'Increase by 1' }));
  expect(onChange).toHaveBeenLastCalledWith(8);
});

it('decimal steps are rounded to two places', () => {
  const { onChange } = setup({ value: 0.3, min: 0, max: 1, step: 0.1 });
  fireEvent.click(screen.getByRole('button', { name: 'Increase by 0.1' }));
  expect(onChange).toHaveBeenLastCalledWith(0.4);
  fireEvent.click(screen.getByRole('button', { name: 'Decrease by 0.1' }));
  expect(onChange).toHaveBeenLastCalledWith(0.2);
});

it('typing reports the number, and an empty field reports nothing', () => {
  const { onChange } = setup();
  const field = screen.getByRole('spinbutton', { name: 'Parallel uploads' });
  fireEvent.change(field, { target: { value: '6' } });
  expect(onChange).toHaveBeenLastCalledWith(6);
  fireEvent.change(field, { target: { value: '' } });
  expect(onChange).toHaveBeenCalledTimes(1);
});

it('when disabled nothing reacts, and the unit is shown', () => {
  const { onChange } = setup({ disabled: true, unit: 'MB/s' });
  expect(screen.getByRole('button', { name: 'Decrease by 1' }).disabled).toBe(true);
  expect(screen.getByRole('button', { name: 'Increase by 1' }).disabled).toBe(true);
  expect(screen.getByRole('spinbutton', { name: 'Parallel uploads' }).disabled).toBe(true);
  expect(screen.getByText('MB/s')).toBeTruthy();
  expect(onChange).not.toHaveBeenCalled();
});
