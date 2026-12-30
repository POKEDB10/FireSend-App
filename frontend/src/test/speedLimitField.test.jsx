// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { SettingField } from '../pages/settings/SettingField.jsx';
import { SETTINGS_FIELDS } from '../pages/settings/settingsSchema.js';

afterEach(cleanup);
const field = SETTINGS_FIELDS.find((one) => one.factor);
const show = (value) => {
  const onChange = vi.fn();
  render(<SettingField field={field} value={value} onChange={onChange} />);
  return { onChange, box: screen.getByRole('spinbutton') };
};

it('a small speed limit neither reads nor saves as "no limit"', () => {
  const { onChange, box } = show(4); // KiB/s
  expect(Number(box.value)).toBeCloseTo(0.0041, 5);
  fireEvent.change(box, { target: { value: '0.0004' } });
  expect(onChange).toHaveBeenLastCalledWith(1);
  fireEvent.change(box, { target: { value: '0' } });
  expect(onChange).toHaveBeenLastCalledWith(0);
});

it('a usual limit is shown as it was typed', () => {
  const { onChange, box } = show(0);
  fireEvent.change(box, { target: { value: '12.5' } });
  const stored = onChange.mock.lastCall[0];
  cleanup();
  expect(show(stored).box.value).toBe('12.5');
});
