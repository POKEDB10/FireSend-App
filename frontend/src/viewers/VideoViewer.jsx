import { memo, useCallback, useRef, useState } from 'react';
import AppIcon from '../components/AppIcon.jsx';
import IconButtonWithTooltip from '../components/IconButtonWithTooltip.jsx';
import { Button } from '../components/ui/Button.jsx';
import { Select } from '../components/ui/Input.jsx';

function formatTime(seconds) {
  const s = Math.max(0, Math.floor(Number(seconds || 0)));
  const mins = Math.floor(s / 60);
  const secs = s % 60;
  const hrs = Math.floor(mins / 60);
  const remMins = mins % 60;
  if (hrs > 0) {
    return `${hrs}:${String(remMins).padStart(2, '0')}:${String(secs).padStart(2, '0')}`;
  }
  return `${String(mins).padStart(2, '0')}:${String(secs).padStart(2, '0')}`;
}

export function VideoViewer({ src, meta, onMetadataExtracted, onError }) {
  const videoRef = useRef(null);
  const [playing, setPlaying] = useState(false);
  const [currentTime, setCurrentTime] = useState(0);
  const [duration, setDuration] = useState(0);
  const [volume, setVolume] = useState(1);
  const [muted, setMuted] = useState(false);
  const [playbackRate, setPlaybackRate] = useState(1);
  const [loop, setLoop] = useState(false);
  const [videoInfo, setVideoInfo] = useState(null);

  const canPip = typeof document !== 'undefined' && 'pictureInPictureEnabled' in document && document.pictureInPictureEnabled;

  const metaSize = meta?.size;
  const handleLoadedMetadata = useCallback(() => {
    const video = videoRef.current;
    if (!video) return;
    const dur = video.duration || 0;
    const width = video.videoWidth || 0;
    const height = video.videoHeight || 0;
    setDuration(dur);

    // Calculate coarse average bitrate estimate (labeled as estimate in UI)
    let avgBitrateKbps = null;
    if (metaSize && dur > 0) {
      avgBitrateKbps = Math.round((metaSize * 8) / dur / 1000);
    }

    const info = {
      width,
      height,
      duration: dur,
      aspect: width && height ? (width / height).toFixed(2) : null,
      avgBitrateKbps,
    };
    setVideoInfo(info);
    onMetadataExtracted?.(info);
  }, [metaSize, onMetadataExtracted]);

  const togglePlay = useCallback(() => {
    const video = videoRef.current;
    if (!video) return;
    if (video.paused) {
      video.play().catch(() => {});
      setPlaying(true);
    } else {
      video.pause();
      setPlaying(false);
    }
  }, []);

  const handleTimeUpdate = () => {
    if (videoRef.current) {
      setCurrentTime(videoRef.current.currentTime);
    }
  };

  const handleSeek = (e) => {
    const target = Number(e.target.value);
    setCurrentTime(target);
    if (videoRef.current) {
      videoRef.current.currentTime = target;
    }
  };

  const handleVolumeChange = useCallback((e) => {
    const val = Number(e.target.value);
    setVolume(val);
    if (videoRef.current) {
      videoRef.current.volume = val;
      videoRef.current.muted = val === 0;
      setMuted(val === 0);
    }
  }, []);

  const toggleMute = useCallback(() => {
    if (!videoRef.current) return;
    const next = !muted;
    setMuted(next);
    videoRef.current.muted = next;
    // Turned down to nothing it would stay silent.
    if (!next && volume === 0) {
      videoRef.current.volume = 1;
      setVolume(1);
    }
  }, [muted, volume]);

  const handleRateChange = (rate) => {
    setPlaybackRate(rate);
    if (videoRef.current) {
      videoRef.current.playbackRate = rate;
    }
  };

  const toggleLoop = () => {
    const next = !loop;
    setLoop(next);
    if (videoRef.current) {
      videoRef.current.loop = next;
    }
  };

  const togglePip = async () => {
    if (!videoRef.current || !canPip) return;
    try {
      if (document.pictureInPictureElement) {
        await document.exitPictureInPicture();
      } else {
        await videoRef.current.requestPictureInPicture();
      }
    } catch (_e) {
      // Best effort on supported platforms
    }
  };

  const toggleFullscreen = useCallback(() => {
    if (!videoRef.current) return;
    if (document.fullscreenElement) {
      document.exitFullscreen().catch(() => {});
    } else {
      videoRef.current.requestFullscreen().catch(() => {});
    }
  }, []);

  const handleKeyDown = useCallback((e) => {
    if (e.ctrlKey || e.metaKey || e.altKey || ['INPUT', 'TEXTAREA', 'SELECT'].includes(e.target?.tagName)) return;
    const video = videoRef.current;
    if (!video) return;

    switch (e.key.toLowerCase()) {
      case ' ':
      case 'k':
        e.preventDefault();
        togglePlay();
        break;
      case 'arrowleft':
      case 'j':
        e.preventDefault();
        video.currentTime = Math.max(0, video.currentTime - 5);
        setCurrentTime(video.currentTime);
        break;
      case 'arrowright':
      case 'l':
        e.preventDefault();
        video.currentTime = Math.min(video.duration || 100, video.currentTime + 5);
        setCurrentTime(video.currentTime);
        break;
      case 'arrowup':
        e.preventDefault();
        handleVolumeChange({ target: { value: Math.min(1, volume + 0.05) } });
        break;
      case 'arrowdown':
        e.preventDefault();
        handleVolumeChange({ target: { value: Math.max(0, volume - 0.05) } });
        break;
      case 'm':
        e.preventDefault();
        toggleMute();
        break;
      case 'f':
        e.preventDefault();
        toggleFullscreen();
        break;
      default:
        break;
    }
  }, [handleVolumeChange, toggleFullscreen, toggleMute, togglePlay, volume]);

  return (
    <div
      className="fs-viewer-media fs-viewer-media--video"
      tabIndex={0}
      onKeyDown={handleKeyDown}
      style={{ outline: 'none' }}
    >
      <div className="fs-viewer-media__controls">
        <div className="fs-viewer-media__bar">
          <IconButtonWithTooltip label={playing ? 'Pause (Space)' : 'Play (Space)'} onClick={togglePlay} tooltipPlacement="bottom">
            <AppIcon name={playing ? 'pause' : 'play'} size={14} />
          </IconButtonWithTooltip>

          <IconButtonWithTooltip label="Rewind 5s (←)" onClick={() => { if (videoRef.current) { videoRef.current.currentTime = Math.max(0, videoRef.current.currentTime - 5); setCurrentTime(videoRef.current.currentTime); } }} tooltipPlacement="bottom">
            <span style={{ fontSize: 11, fontWeight: 600 }}>-5s</span>
          </IconButtonWithTooltip>
          <IconButtonWithTooltip label="Forward 5s (→)" onClick={() => { if (videoRef.current) { videoRef.current.currentTime = Math.min(videoRef.current.duration || 100, videoRef.current.currentTime + 5); setCurrentTime(videoRef.current.currentTime); } }} tooltipPlacement="bottom">
            <span style={{ fontSize: 11, fontWeight: 600 }}>+5s</span>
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

          <IconButtonWithTooltip label={muted ? 'Unmute (M)' : 'Mute (M)'} onClick={toggleMute} tooltipPlacement="bottom">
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
            <option value={0.5}>0.5x</option>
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

          {canPip ? (
            <IconButtonWithTooltip label="Picture in Picture" onClick={togglePip} tooltipPlacement="bottom">
              <AppIcon name="pip" size={14} />
            </IconButtonWithTooltip>
          ) : null}

          <IconButtonWithTooltip label="Fullscreen (F)" onClick={toggleFullscreen} tooltipPlacement="bottom">
            <AppIcon name="maximize" size={14} />
          </IconButtonWithTooltip>
        </div>

        {videoInfo ? (
          <div style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 11, color: 'var(--fs-muted)', marginLeft: 'auto' }}>
            {videoInfo.width ? <span>{videoInfo.width} × {videoInfo.height}</span> : null}
            {videoInfo.avgBitrateKbps ? (
              <span title="Average bitrate calculated from duration and file size">
                ~{videoInfo.avgBitrateKbps} kbps (est.)
              </span>
            ) : null}
          </div>
        ) : null}
      </div>

      <div className="fs-viewer-media__stage">
        <video
          ref={videoRef}
          src={src}
          playsInline
          preload="metadata"
          onError={onError}
          onLoadedMetadata={handleLoadedMetadata}
          onTimeUpdate={handleTimeUpdate}
          onPlay={() => setPlaying(true)}
          onPause={() => setPlaying(false)}
          onClick={togglePlay}
          style={{
            maxWidth: '90%',
            maxHeight: '90%',
            outline: 'none',
            transform: 'translateZ(0)',
            willChange: 'transform',
            backfaceVisibility: 'hidden',
            objectFit: 'contain',
            boxShadow: 'var(--fs-shadow-pop)',
            borderRadius: 6,
          }}
        />
      </div>
    </div>
  );
}

export default memo(VideoViewer);
