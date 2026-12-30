// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import ImageViewer from '../viewers/ImageViewer.jsx';

afterEach(cleanup);

function setup() {
  const onMetadataExtracted = vi.fn();
  const { container } = render(<ImageViewer src="blob:photo" meta={{ name: 'photo.png', size: 2400000 }} onMetadataExtracted={onMetadataExtracted} />);
  const img = screen.getByAltText('photo.png');
  return { img, onMetadataExtracted, root: container.firstChild, stage: container.querySelector('.fs-viewer-media__stage') };
}
const btn = (name) => screen.getByRole('button', { name });
const zoomLabel = () => screen.getByText(/^(Fit|\d+%)$/).textContent;

it('when the image loads it shows its size in pixels, megapixels and bytes and reports them', () => {
  const { img, onMetadataExtracted } = setup();
  Object.defineProperty(img, 'naturalWidth', { value: 4000, configurable: true });
  Object.defineProperty(img, 'naturalHeight', { value: 3000, configurable: true });
  fireEvent.load(img);
  expect(screen.getByText(/4000 . 3000 px/)).toBeTruthy();
  expect(screen.getByText('(12.00 MP)')).toBeTruthy();
  expect(screen.getByText('2.4 MB')).toBeTruthy();
  expect(onMetadataExtracted).toHaveBeenCalledWith({ width: 4000, height: 3000, megapixels: '12.00', aspect: '1.33' });
});

it('Zoom In and Zoom Out step by 25 percent and leave Fit; 100% Size and Fit reset', () => {
  const { img } = setup();
  expect(zoomLabel()).toBe('Fit');
  fireEvent.click(btn('Zoom In (+)'));
  expect(zoomLabel()).toBe('125%');
  expect(img.style.transform).toContain('scale(1.25)');
  fireEvent.click(btn('Zoom Out (-)'));
  fireEvent.click(btn('Zoom Out (-)'));
  expect(zoomLabel()).toBe('75%');
  fireEvent.click(btn('100% Size (0)'));
  expect(zoomLabel()).toBe('100%');
  fireEvent.click(btn('Fit to Screen (F)'));
  expect(zoomLabel()).toBe('Fit');
  expect(img.style.transform).toBe('rotate(0deg)');
});

it('Rotate turns the image a quarter at a time and wraps after a full turn', () => {
  const { img } = setup();
  const rotate = screen.getByRole('button', { name: /^Rotate 90/ });
  fireEvent.click(rotate);
  expect(img.style.transform).toBe('rotate(90deg)');
  fireEvent.click(rotate);
  fireEvent.click(rotate);
  fireEvent.click(rotate);
  expect(img.style.transform).toBe('rotate(0deg)');
});

it('the keys + - 0 r and f do the same as the buttons', () => {
  const { img, root } = setup();
  fireEvent.keyDown(root, { key: '+' });
  expect(zoomLabel()).toBe('125%');
  fireEvent.keyDown(root, { key: '-' });
  fireEvent.keyDown(root, { key: '-' });
  expect(zoomLabel()).toBe('75%');
  fireEvent.keyDown(root, { key: '0' });
  expect(zoomLabel()).toBe('100%');
  fireEvent.keyDown(root, { key: 'r' });
  expect(img.style.transform).toContain('rotate(90deg)');
  fireEvent.keyDown(root, { key: 'f' });
  expect(zoomLabel()).toBe('Fit');
});

it('the wheel zooms in and out; dragging pans only when not in Fit', () => {
  const { img, stage } = setup();
  fireEvent.mouseDown(stage, { button: 0, clientX: 10, clientY: 10 });
  fireEvent.mouseMove(stage, { clientX: 50, clientY: 30 });
  expect(img.style.transform).toBe('rotate(0deg)');
  fireEvent.wheel(stage, { deltaY: -100 });
  expect(zoomLabel()).toBe('115%');
  fireEvent.wheel(stage, { deltaY: 100 });
  expect(zoomLabel()).toBe('100%');
  fireEvent.mouseDown(stage, { button: 0, clientX: 10, clientY: 10 });
  fireEvent.mouseMove(stage, { clientX: 50, clientY: 30 });
  fireEvent.mouseUp(stage);
  expect(img.style.transform).toContain('translate3d(40px, 20px, 0)');
  fireEvent.mouseMove(stage, { clientX: 90, clientY: 90 });
  expect(img.style.transform).toContain('translate3d(40px, 20px, 0)');
});
