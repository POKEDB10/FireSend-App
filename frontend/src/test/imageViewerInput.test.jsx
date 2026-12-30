// @vitest-environment jsdom
import { cleanup, createEvent, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import ImageViewer from '../viewers/ImageViewer.jsx';
import VideoViewer from '../viewers/VideoViewer.jsx';

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it('zooms by the wheel without scrolling the picture', () => {
  const { container } = render(<ImageViewer src="x.png" meta={{ name: 'x' }} />);
  const stage = container.querySelector('.fs-viewer-media__stage');
  const added = vi.spyOn(EventTarget.prototype, 'addEventListener');
  render(<ImageViewer src="y.png" meta={{ name: 'y' }} />);
  // React's own wheel listener is passive: preventDefault does nothing in it.
  expect(added.mock.calls.filter(([type, , options]) => type === 'wheel' && options?.passive === false)).toHaveLength(1);
  const wheel = createEvent.wheel(stage, { deltaY: -100 });
  fireEvent(stage, wheel);
  expect(wheel.defaultPrevented).toBe(true);
  expect(screen.getByText('115%')).toBeTruthy();
});

it('a sideways wheel does not zoom', () => {
  const { container } = render(<ImageViewer src="x.png" meta={{ name: 'x' }} />);
  fireEvent.wheel(container.querySelector('.fs-viewer-media__stage'), { deltaX: 50, deltaY: 0 });
  expect(screen.getByText('Fit')).toBeTruthy();
});

it('leaves Ctrl shortcuts to the app', () => {
  const { container } = render(<ImageViewer src="x.png" meta={{ name: 'x' }} />);
  const viewer = container.firstChild;
  fireEvent.keyDown(viewer, { key: 'r', ctrlKey: true });
  expect(screen.getByAltText('x').style.transform).toBe('rotate(0deg)');
  fireEvent.keyDown(viewer, { key: 'r' });
  expect(screen.getByAltText('x').style.transform).toBe('rotate(90deg)');
});

it('leaves Ctrl shortcuts to the app in the video viewer', () => {
  const { container } = render(<VideoViewer src="x.mp4" meta={{ name: 'x' }} />);
  const full = vi.fn(() => Promise.resolve());
  container.querySelector('video').requestFullscreen = full;
  fireEvent.keyDown(container.firstChild, { key: 'f', ctrlKey: true });
  expect(full).not.toHaveBeenCalled();
  fireEvent.keyDown(container.firstChild, { key: 'f' });
  expect(full).toHaveBeenCalledTimes(1);
});
