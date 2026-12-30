import { memo, useCallback, useRef, useState } from 'react';
import AppIcon from '../components/AppIcon.jsx';
import IconButtonWithTooltip from '../components/IconButtonWithTooltip.jsx';
import { Button } from '../components/ui/Button.jsx';
import { Select } from '../components/ui/Input.jsx';

function formatTime(seconds) {
  const s = Math.max(0, Math.floor(Number(seconds || 0)));
  const mins = Math.floor(s / 60);
  const secs = s % 60;
  return `${String(mins).padStart(2, '0')}:${String(secs).padStart(2, '0')}`;
}

export function AudioViewer({ src, meta, onMetadataExtracted, onError }) {
  const audioRef = useRef(null);
  const [playing, setPlaying] = useState(false);
  const [currentTime, setCurrentTime] = useState(0);
  const [duration, setDuration] = useState(0);
  const [volume, setVolume] = useState(1);
  const [muted, setMuted] = useState(false);
  const [playbackRate, setPlaybackRate] = useState(1);
  const [loop, setLoop] = useState(false);

  const handleLoadedMetadata = useCallback(() => {
    const audio = audioRef.current;
    if (!audio) return;
    const dur = audio.duration || 0;
    setDuration(dur);
    onMetadataExtracted?.({ duration: dur });
  }, [onMetadataExtracted]);

  const togglePlay = () => {
    const audio = audioRef.current;
    if (!audio) return;
    if (audio.paused) {
      audio.play().catch(() => {});
      setPlaying(true);
    } else {
      audio.pause();
      setPlaying(false);
    }
  };

  const handleTimeUpdate = () => {
    if (audioRef.current) {
      setCurrentTime(audioRef.current.currentTime);
    }
  };

  const handleSeek = (e) => {
    const target = Number(e.target.value);
    setCurrentTime(target);
    if (audioRef.current) {
      audioRef.current.currentTime = target;
    }
  };

  const handleVolumeChange = (e) => {
    const val = Number(e.target.value);
    setVolume(val);
    if (audioRef.current) {
      audioRef.current.volume = val;
      audioRef.current.muted = val === 0;
      setMuted(val === 0);
    }
  };

  const toggleMute = () => {
    if (!audioRef.current) return;
    const next = !muted;
    setMuted(next);
    // Turned down to nothing it would stay silent.
    if (!next && volume === 0) {
      audioRef.current.volume = 1;
      setVolume(1);
    }
    audioRef.current.muted = next;
  };

  const handleRateChange = (rate) => {
    setPlaybackRate(rate);
    if (audioRef.current) {
      audioRef.current.playbackRate = rate;
    }
  };

  const toggleLoop = () => {
    const next = !loop;
    setLoop(next);
    if (audioRef.current) {
      audioRef.current.loop = next;
    }
  };

  return (
    <div className="fs-viewer-media fs-viewer-media--audio">
      <div className="fs-viewer-media__controls">
        <div className="fs-viewer-media__bar">
          <IconButtonWithTooltip label={playing ? 'Pause' : 'Play'} onClick={togglePlay} tooltipPlacement="bottom">
            <AppIcon name={playing ? 'pause' : 'play'} size={14} />
          </IconButtonWithTooltip>

          <span style={{ fontSize: 11, color: 'var(--fs-text)', fontVariantNumeric: 'tabular-nums' }}>
            {formatTime(currentTime)} / {formatTime(duration)}
          </span>

          <input
            type="range"
            aria-label="Position"
            className="fs-viewer-media__seek"
            min={0}
            max={duration || 100}
            step={0.1}
            value={currentTime}
            onChange={handleSeek}
          />

          <IconButtonWithTooltip label={muted ? 'Unmute' : 'Mute'} onClick={toggleMute} tooltipPlacement="bottom">
            <AppIcon name={muted ? 'volume-x' : 'volume'} size={14} />
          </IconButtonWithTooltip>

          <input
            type="range"
            aria-label="Volume"
            min={0}
            max={1}
            step={0.05}
            value={muted ? 0 : volume}
            onChange={handleVolumeChange}
            style={{ width: 60, cursor: 'pointer' }}
          />

          <Select
            value={playbackRate}
            onChange={(e) => handleRateChange(Number(e.target.value))} variant="select"
          >
            <option value={0.75}>0.75x</option>
            <option value={1}>1.0x</option>
            <option value={1.25}>1.25x</option>
            <option value={1.5}>1.5x</option>
            <option value={2}>2.0x</option>
          </Select>

          <Button
            onClick={toggleLoop} variant="chrome" active={loop} aria-pressed={loop}
          >
            Loop
          </Button>
        </div>
      </div>

      <div className="fs-viewer-media__stage" style={{ minHeight: 180, display: 'flex', flexDirection: 'column', alignItems: 'center', justifyContent: 'center', gap: 16 }}>
        <div style={{ width: 80, height: 80, borderRadius: '50%', background: 'var(--fs-accent-soft)', display: 'grid', placeItems: 'center', color: 'var(--fs-accent)' }}>
          <AppIcon name="volume" size={36} />
        </div>
        <div style={{ fontSize: 14, fontWeight: 600, color: 'var(--fs-text)' }}>
          {meta?.name || 'Audio Track'}
        </div>
        <audio
          ref={audioRef}
          src={src}
          onError={onError}
          onLoadedMetadata={handleLoadedMetadata}
          onTimeUpdate={handleTimeUpdate}
          onPlay={() => setPlaying(true)}
          onPause={() => setPlaying(false)}
          style={{ display: 'none' }}
        />
      </div>
    </div>
  );
}

export default memo(AudioViewer);
