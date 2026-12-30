/** Two short notes, made here: no sound file to ship. */
export function playDone() {
  try {
    const audio = new AudioContext();
    const volume = audio.createGain();
    volume.gain.value = 0.08;
    volume.connect(audio.destination);
    [660, 880].forEach((pitch, n) => {
      const note = audio.createOscillator();
      note.frequency.value = pitch;
      note.connect(volume);
      note.start(audio.currentTime + n * 0.14);
      note.stop(audio.currentTime + (n + 1) * 0.14);
      if (n) note.onended = () => audio.close();
    });
  } catch {
    // No sound device.
  }
}
