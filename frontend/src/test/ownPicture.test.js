// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { readPicture } from '../theme/ownPicture.js';

afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

it.each([
  ['notes.txt', 'FireSend cannot read this file as a picture.'],
  ['large.png', 'This picture is too large to keep.'],
])('refuses %s and releases its object URL', async (name, message) => {
  vi.stubGlobal('URL', { createObjectURL: () => 'blob:picture', revokeObjectURL: vi.fn() });
  vi.stubGlobal('Image', class {
    naturalWidth = 3200;
    naturalHeight = 1800;
    async decode() { if (name === 'notes.txt') throw new Error('decode failed'); }
  });
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({ drawImage: vi.fn() });
  const encode = vi.spyOn(HTMLCanvasElement.prototype, 'toDataURL').mockReturnValue('x'.repeat(700001));
  await expect(readPicture(new File(['data'], name))).rejects.toThrow(message);
  expect(encode).toHaveBeenCalledTimes(name === 'notes.txt' ? 0 : 5);
  expect(URL.revokeObjectURL).toHaveBeenCalledWith('blob:picture');
});
