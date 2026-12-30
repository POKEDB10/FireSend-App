// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import AudioViewer from '../viewers/AudioViewer.jsx';

// jsdom has no media playback: play and pause are stubbed and the element gets plain time fields.
let paused = true;
beforeEach(() => {
  paused = true;
  vi.spyOn(HTMLMediaElement.prototype, 'play').mockImplementation(() => { paused = false; return Promise.resolve(); });
  vi.spyOn(HTMLMediaElement.prototype, 'pause').mockImplementation(() => { paused = true; });
  vi.spyOn(HTMLMediaElement.prototype, 'paused', 'get').mockImplementation(() => paused);
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

function setup() {
  const onMetadataExtracted = vi.fn();
  const { container } = render(<AudioViewer src="blob:song" meta={{ size: 1000 }} onMetadataExtracted={onMetadataExtracted} />);
  const audio = container.querySelector('audio');
  Object.defineProperty(audio, 'currentTime', { value: 0, writable: true, configurable: true });
  Object.defineProperty(audio, 'duration', { value: 185, configurable: true });
  return { audio, onMetadataExtracted, sliders: () => container.querySelectorAll('input[type="range"]') };
}
const btn = (name) => screen.getByRole('button', { name });

it('Play and Pause start and stop the track, and the button says which', () => {
  setup();
  fireEvent.click(btn('Play'));
  expect(HTMLMediaElement.prototype.play).toHaveBeenCalledTimes(1);
  fireEvent.click(btn('Pause'));
  expect(HTMLMediaElement.prototype.pause).toHaveBeenCalledTimes(1);
  expect(btn('Play')).toBeTruthy();
});

it('when the track loads it shows and reports its length; the seek bar moves to the chosen second', () => {
  const { audio, onMetadataExtracted, sliders } = setup();
  fireEvent.loadedMetadata(audio);
  expect(screen.getByText('00:00 / 03:05')).toBeTruthy();
  expect(onMetadataExtracted).toHaveBeenCalledWith({ duration: 185 });
  fireEvent.change(sliders()[0], { target: { value: '65' } });
  expect(audio.currentTime).toBe(65);
  expect(screen.getByText('01:05 / 03:05')).toBeTruthy();
});

it('Mute toggles the sound; the volume bar sets the volume and mutes at zero', () => {
  const { audio, sliders } = setup();
  fireEvent.click(btn('Mute'));
  expect(audio.muted).toBe(true);
  fireEvent.click(btn('Unmute'));
  expect(audio.muted).toBe(false);
  fireEvent.change(sliders()[1], { target: { value: '0.25' } });
  expect(audio.volume).toBe(0.25);
  fireEvent.change(sliders()[1], { target: { value: '0' } });
  expect(audio.muted).toBe(true);
  fireEvent.click(btn('Unmute'));
  expect([audio.muted, audio.volume, sliders()[1].value]).toEqual([false, 1, '1']);
});

it('the speed list sets the playback rate and Loop turns looping on and off', () => {
  const { audio } = setup();
  fireEvent.change(screen.getByRole('combobox'), { target: { value: '0.75' } });
  expect(audio.playbackRate).toBe(0.75);
  fireEvent.click(btn('Loop'));
  expect(audio.loop).toBe(true);
  fireEvent.click(btn('Loop'));
  expect(audio.loop).toBe(false);
});
