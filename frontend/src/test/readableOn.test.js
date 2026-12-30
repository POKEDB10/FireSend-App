import { expect, it } from 'vitest';
import { getContrastRatio, readableOn } from '../theme/themeEngine.js';

it.each([
  ['#1a1a1a', '#eeeeee', '#222222', 4.5],
  ['#ffffff', '#111111', '#eeeeee', 7],
])('keeps readable colours and corrects low contrast on %s', (bg, good, poor, needed) => {
  expect(readableOn(good, bg, needed)).toBe(good);
  expect(getContrastRatio(poor, bg)).toBeLessThan(needed);
  expect(getContrastRatio(readableOn(poor, bg, needed), bg)).toBeGreaterThanOrEqual(needed);
});
