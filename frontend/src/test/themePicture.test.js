// @vitest-environment jsdom
import { existsSync } from 'node:fs';
import { afterEach, expect, it } from 'vitest';
import {
  applyThemeTokens, BUILTIN_THEMES, cleanPicture, exportThemeToJson, importThemeFromJson, pictureLayout,
} from '../theme/themeEngine.js';

const PNG = 'data:image/png;base64,iVBORw0KGgo=';
const dark = BUILTIN_THEMES[0];
const root = document.documentElement;
afterEach(() => applyThemeTokens(dark));

it('a picture is an image stored in the theme, never an address', () => {
  expect(cleanPicture({ src: PNG, strength: 500, place: 'nowhere' })).toEqual({ src: PNG, strength: 60, place: 'right' });
  for (const src of ['https://example.com/a.png', 'data:image/svg+xml;base64,AAAA', `${PNG}");x:url("`, 'constructor', '', null]) {
    expect(cleanPicture({ src })).toBeNull();
  }
});

it('keeps old pictures intact and only accepts finite rounded dimensions and known fits', () => {
  const old = { src: PNG, place: 'right', strength: 20 };
  expect(cleanPicture(old)).toEqual(old);
  expect(cleanPicture({ ...old, fit: 'tile', size: 400, x: -1, y: 62.6 })).toEqual({
    ...old, fit: 'tile', size: 300, x: 0, y: 63,
  });
  expect(cleanPicture({ ...old, size: 0, x: 150, y: -10 })).toMatchObject({ size: 5, x: 100, y: 0 });
  expect(cleanPicture({ ...old, fit: 'constructor', size: Infinity, x: '50%', y: null })).toEqual(old);
});

it('uses window and preview dimensions for tile origins and legacy sizes', () => {
  const picture = { place: 'left' };
  expect(pictureLayout(picture, true)).toMatchObject({ backgroundPosition: '0% 100%', backgroundSize: 'auto min(92cqh, 60cqw)' });
  expect(pictureLayout({ place: 'center' }).backgroundPosition).toBe('50% 100%');
  expect(pictureLayout({ ...picture, fit: 'contain' }).backgroundSize).toBe('contain');
  expect(pictureLayout({ ...picture, fit: 'size' }).backgroundSize).toBe('60% auto');
  expect(pictureLayout({ ...picture, fit: 'tile' }, true)).toMatchObject({
    backgroundPosition: '0cqw 100cqh', backgroundSize: '30% auto', backgroundRepeat: 'repeat',
  });
});

it('the picture comes and goes with the theme', () => {
  applyThemeTokens({ ...dark, picture: { src: PNG, strength: 20, place: 'fill' } });
  expect(root.dataset.picture).toBe('fill');
  expect(root.style.getPropertyValue('--fs-picture')).toBe(`url("${PNG}")`);
  expect(root.style.getPropertyValue('--fs-picture-place')).toBe('50% 50%');
  expect(root.style.getPropertyValue('--fs-picture-size')).toBe('cover');
  expect(root.style.getPropertyValue('--fs-picture-repeat')).toBe('no-repeat');
  applyThemeTokens({ ...dark, picture: { src: PNG, fit: 'tile', size: 24, x: 12, y: 80 } });
  expect(root.style.getPropertyValue('--fs-picture-place')).toBe('12vw 80vh');
  expect(root.style.getPropertyValue('--fs-picture-size')).toBe('24% auto');
  expect(root.style.getPropertyValue('--fs-picture-repeat')).toBe('repeat');
  applyThemeTokens(dark);
  for (const part of ['place', 'size', 'repeat']) expect(root.style.getPropertyValue(`--fs-picture-${part}`)).toBe('');
  expect(root.dataset.picture).toBeUndefined();
  expect(root.style.getPropertyValue('--fs-picture')).toBe('');
});

it('export and import keep the picture', () => {
  const theme = { ...dark, picture: { src: PNG, strength: 20, place: 'left' } };
  expect(importThemeFromJson(exportThemeToJson(theme)).picture).toEqual(theme.picture);
  Object.assign(theme.picture, { fit: 'size', size: 110, x: 15, y: 0 });
  expect(importThemeFromJson(exportThemeToJson(theme)).picture).toEqual(theme.picture);
  expect(importThemeFromJson(exportThemeToJson(dark))).not.toHaveProperty('picture');
});

it('the app ships no picture, and a theme that asks for the old one keeps its colours', () => {
  expect(BUILTIN_THEMES.filter((theme) => theme.picture)).toEqual([]);
  expect(existsSync('public/themes')).toBe(false);
  applyThemeTokens({ ...dark, picture: { src: 'miku', strength: 28, place: 'right' } });
  expect(root.dataset.picture).toBeUndefined();
});
