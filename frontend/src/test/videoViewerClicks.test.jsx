// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import VideoViewer from '../viewers/VideoViewer.jsx';

// jsdom has no media playback: play / pause / fullscreen are stubbed and the element gets plain time fields.
let paused = true;
beforeEach(() => {
  paused = true;
  vi.spyOn(HTMLMediaElement.prototype, 'play').mockImplementation(() => { paused = false; return Promise.resolve(); });
  vi.spyOn(HTMLMediaElement.prototype, 'pause').mockImplementation(() => { paused = true; });
  vi.spyOn(HTMLMediaElement.prototype, 'paused', 'get').mockImplementation(() => paused);
  HTMLElement.prototype.requestFullscreen = vi.fn(() => Promise.resolve());
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); delete HTMLElement.prototype.requestFullscreen; });

function setup(props = {}) {
  const onMetadataExtracted = vi.fn();
  const { container } = render(<VideoViewer src="blob:clip" meta={{ size: 7500000 }} onMetadataExtracted={onMetadataExtracted} {...props} />);
  const video = container.querySelector('video');
  Object.defineProperty(video, 'currentTime', { value: 0, writable: true, configurable: true });
  Object.defineProperty(video, 'duration', { value: 60, configurable: true });
  Object.defineProperty(video, 'videoWidth', { value: 1920, configurable: true });
  Object.defineProperty(video, 'videoHeight', { value: 1080, configurable: true });
  return { video, onMetadataExtracted, root: container.firstChild, sliders: () => container.querySelectorAll('input[type="range"]') };
}
const btn = (name) => screen.getByRole('button', { name });

it('Play and a click on the video start and pause playback, and the button says which', () => {
  const { video } = setup();
  fireEvent.click(btn('Play (Space)'));
  expect(HTMLMediaElement.prototype.play).toHaveBeenCalledTimes(1);
  fireEvent.click(btn('Pause (Space)'));
  expect(HTMLMediaElement.prototype.pause).toHaveBeenCalledTimes(1);
  fireEvent.click(video);
  expect(btn('Pause (Space)')).toBeTruthy();
});

it('when the video loads it shows the length, size and estimated bitrate and reports them', () => {
  const { video, onMetadataExtracted } = setup();
  fireEvent.loadedMetadata(video);
  expect(screen.getByText('00:00 / 01:00')).toBeTruthy();
  expect(screen.getByText(/1920 . 1080/)).toBeTruthy();
  expect(screen.getByText('~1000 kbps (est.)')).toBeTruthy();
  expect(onMetadataExtracted).toHaveBeenCalledWith({ width: 1920, height: 1080, duration: 60, aspect: '1.78', avgBitrateKbps: 1000 });
});

it('Rewind and Forward move 5 seconds and stop at the start and the end', () => {
  const { video } = setup();
  fireEvent.loadedMetadata(video);
  fireEvent.click(btn(/^Rewind 5s/));
  expect(video.currentTime).toBe(0);
  video.currentTime = 57;
  fireEvent.click(btn(/^Forward 5s/));
  expect(video.currentTime).toBe(60);
  expect(screen.getByText('01:00 / 01:00')).toBeTruthy();
  fireEvent.click(btn(/^Rewind 5s/));
  expect(video.currentTime).toBe(55);
});

it('the seek bar moves the video to the chosen second', () => {
  const { video, sliders } = setup();
  fireEvent.loadedMetadata(video);
  fireEvent.change(sliders()[0], { target: { value: '30' } });
  expect(video.currentTime).toBe(30);
  expect(screen.getByText('00:30 / 01:00')).toBeTruthy();
});

it('Mute toggles the sound; the volume bar sets the volume and mutes at zero', () => {
  const { video, sliders } = setup();
  fireEvent.click(btn('Mute (M)'));
  expect(video.muted).toBe(true);
  expect(sliders()[1].value).toBe('0');
  fireEvent.click(btn('Unmute (M)'));
  expect(video.muted).toBe(false);
  fireEvent.change(sliders()[1], { target: { value: '0.5' } });
  expect(video.volume).toBe(0.5);
  fireEvent.change(sliders()[1], { target: { value: '0' } });
  expect(video.muted).toBe(true);
  fireEvent.click(btn('Unmute (M)'));
  expect([video.muted, video.volume, sliders()[1].value]).toEqual([false, 1, '1']);
});

it('the speed list sets the playback rate and Loop turns looping on and off', () => {
  const { video } = setup();
  fireEvent.change(screen.getByRole('combobox'), { target: { value: '1.5' } });
  expect(video.playbackRate).toBe(1.5);
  fireEvent.click(btn('Loop'));
  expect(video.loop).toBe(true);
  fireEvent.click(btn('Loop'));
  expect(video.loop).toBe(false);
});

it('Fullscreen asks the video for full screen; Picture in Picture is hidden where it is not supported', () => {
  const { video } = setup();
  fireEvent.click(btn('Fullscreen (F)'));
  expect(HTMLElement.prototype.requestFullscreen).toHaveBeenCalledTimes(1);
  expect(HTMLElement.prototype.requestFullscreen.mock.contexts[0]).toBe(video);
  expect(screen.queryByRole('button', { name: 'Picture in Picture' })).toBeNull();
});

it('keys work on the player but not inside its controls', () => {
  const { video, root } = setup();
  fireEvent.loadedMetadata(video);
  fireEvent.keyDown(root, { key: ' ' });
  expect(btn('Pause (Space)')).toBeTruthy();
  fireEvent.keyDown(root, { key: 'ArrowRight' });
  expect(video.currentTime).toBe(5);
  fireEvent.keyDown(root, { key: 'm' });
  expect(video.muted).toBe(true);
  fireEvent.keyDown(root, { key: 'f' });
  expect(HTMLElement.prototype.requestFullscreen).toHaveBeenCalledTimes(1);
  fireEvent.keyDown(screen.getByRole('combobox'), { key: 'k' });
  expect(btn('Pause (Space)')).toBeTruthy();
  expect(HTMLMediaElement.prototype.pause).not.toHaveBeenCalled();
});
