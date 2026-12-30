// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import AppIcon from '../components/AppIcon.jsx';
import { ImageViewer } from '../viewers/ImageViewer.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const FALLBACK = 'circle[r="3"][opacity="0.25"]';
const markup = (name) => {
  const { container, unmount } = render(<AppIcon name={name} />);
  const html = container.querySelector('svg').innerHTML;
  const fallback = !!container.querySelector(FALLBACK);
  unmount();
  return { html, fallback };
};

afterEach(cleanup);

it('rotate-cw is drawn and looks different from reload (refresh-cw) and fit', () => {
  const rotate = markup('rotate-cw');
  expect(rotate.fallback).toBe(false);
  expect(rotate.html).not.toBe(markup('refresh-cw').html);
  expect(rotate.html).not.toBe(markup('fit').html);
});

it('both viewers use rotate-cw for "Rotate 90° (R)"', () => {
  for (const file of ['viewers/ImageViewer.jsx', 'viewers/PdfViewer.jsx']) {
    const src = readFileSync(join(SRC, file), 'utf8');
    expect(src, file).toMatch(/label="Rotate 90° \(R\)"[^>]*>\s*<AppIcon name="rotate-cw"/);
  }
});

it('clicking Rotate in the image viewer turns the image by 90 degrees', () => {
  render(<ImageViewer src="data:image/png;base64,iVBORw0KGgo=" meta={{ size: 10 }} />);
  const img = document.querySelector('img');
  expect(img.style.transform).toContain('rotate(0deg)');
  fireEvent.click(screen.getByLabelText('Rotate 90° (R)'));
  expect(img.style.transform).toContain('rotate(90deg)');
});
