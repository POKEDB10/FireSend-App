import { memo, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { desktopClient } from '../client/desktopClient.js';
import { SPEED_POSITION_KEY, SPEED_RESET_KEY } from '../services/layoutReset.js';
import AppIcon from './AppIcon.jsx';
import { Button, IconButton } from './ui/Button.jsx';
import { formatRate, timeLeft } from '../utils/displayFormat.js';

function parsePosition(raw) {
  try {
    const point = JSON.parse(raw);
    if (Number.isFinite(point?.x) && Number.isFinite(point?.y)) return point;
  } catch {
    // Ignore malformed positions from older settings.
  }
  return null;
}

function storedPosition() {
  try {
    return parsePosition(localStorage.getItem(SPEED_POSITION_KEY));
  } catch {
    return null;
  }
}

function savePosition(point) {
  const json = point ? JSON.stringify(point) : null;
  try {
    if (point) {
      localStorage.setItem(SPEED_POSITION_KEY, json);
      localStorage.removeItem(SPEED_RESET_KEY);
    } else {
      localStorage.removeItem(SPEED_POSITION_KEY);
      localStorage.setItem(SPEED_RESET_KEY, '1');
    }
  } catch {
    // Desktop settings still work when local storage is unavailable.
  }
  desktopClient.settings.set({ quickHudPositionJson: json }).then(() => {
    if (!point) localStorage.removeItem(SPEED_RESET_KEY);
  }).catch(() => {});
}

function Rate({ label, speed }) {
  const rate = formatRate(speed);
  return (
    <span className="fs-speed-rate" title={`${label} ${rate}`}>
      {label} <span>{rate}</span>
    </span>
  );
}

const SpeedGraph = memo(function SpeedGraph({ samples }) {
  const max = Math.max(1, ...samples);
  const points = samples.map((value, i) => `${i * 60 / 23},${15 - value * 14 / max}`).join(' ');
  return (
    <svg className="fs-speed-graph" viewBox="0 0 60 16" width="60" height="16" preserveAspectRatio="none" aria-hidden="true">
      <polyline points={points} fill="none" stroke="currentColor" vectorEffect="non-scaling-stroke" />
    </svg>
  );
});

function SpeedBox({ initialPosition, bar, stats, samples, onDock }) {
  const box = useRef(null);
  const drag = useRef(null);
  const current = stats.runningFile;

  function place(x, y) {
    const el = box.current;
    const point = {
      x: Math.max(0, Math.min(x, window.innerWidth - el.offsetWidth)),
      y: Math.max(0, Math.min(y, window.innerHeight - el.offsetHeight)),
    };
    el.style.setProperty('--speed-x', `${point.x}px`);
    el.style.setProperty('--speed-y', `${point.y}px`);
    return point;
  }

  useLayoutEffect(() => {
    if (initialPosition === 'new') {
      const el = box.current;
      savePosition(place(window.innerWidth - el.offsetWidth - 12, bar.current.getBoundingClientRect().top - el.offsetHeight - 12));
      el.focus();
    } else {
      place(initialPosition.x, initialPosition.y);
    }
  }, [initialPosition, bar]);

  function startDrag(event) {
    if (event.button !== 0 || event.target.closest('button')) return;
    const el = box.current;
    el.focus();
    el.setPointerCapture(event.pointerId);
    const rect = el.getBoundingClientRect();
    drag.current = { dx: event.clientX - rect.left, dy: event.clientY - rect.top };
  }

  function move(event) {
    if (!drag.current) return;
    drag.current.point = place(event.clientX - drag.current.dx, event.clientY - drag.current.dy);
  }

  function finishDrag() {
    if (drag.current?.point) savePosition(drag.current.point);
    drag.current = null;
  }

  function moveByKey(event) {
    const step = { ArrowLeft: [-10, 0], ArrowRight: [10, 0], ArrowUp: [0, -10], ArrowDown: [0, 10] }[event.key];
    if (!step || event.target !== box.current) return;
    event.preventDefault();
    event.stopPropagation();
    const rect = box.current.getBoundingClientRect();
    savePosition(place(rect.left + step[0], rect.top + step[1]));
  }

  const name = current?.name || current?.remotePath?.split('/').pop() || current?.localPath?.split(/[\\/]/).pop();
  const eta = current?.speed > 0 ? timeLeft((current.size - current.done) / current.speed) : null;
  return (
    <div
      className="fs-speed-box" role="group" aria-label="Transfer speed" tabIndex={0} ref={box}
      onPointerDown={startDrag} onPointerMove={move} onPointerUp={finishDrag} onLostPointerCapture={finishDrag} onKeyDown={moveByKey}
    >
      <div className="fs-speed-box__header">
        <Rate label="Download" speed={stats.download} />
        <Rate label="Upload" speed={stats.upload} />
        <IconButton className="fs-speed-button" title="Put back into the status bar" aria-label="Put back into the status bar" onClick={onDock}>
          <AppIcon name="restore" size={16} />
        </IconButton>
      </div>
      <SpeedGraph samples={samples} />
      {current && (
        <div className="fs-speed-box__file">
          <span title={name}>{name}</span>
          {current.size > 0 && <span>{Math.min(100, Math.round((current.done || 0) * 100 / current.size))}%</span>}
          {eta && <span>{eta}</span>}
        </div>
      )}
    </div>
  );
}

export default function SpeedStatusBar({ stats, connection, operation, error, active, failed, expanded, onToggle }) {
  const [position, setPosition] = useState(() => storedPosition() ?? undefined);
  const bar = useRef(null);
  const toggleButton = useRef(null);
  const [samples, setSamples] = useState(() => Array(24).fill(0));
  const speed = useRef(0);
  speed.current = stats.upload + stats.download;

  useEffect(() => {
    // Only restore while the user has not chosen a position or explicitly docked.
    if (position !== undefined) return;
    try {
      if (localStorage.getItem(SPEED_RESET_KEY)) {
        savePosition(null);
        return;
      }
    } catch {
      // Fall back to desktop settings.
    }
    let cancelled = false;
    desktopClient.settings.get().then(({ quickHudPositionJson }) => {
      const saved = parsePosition(quickHudPositionJson);
      if (!cancelled && saved) setPosition(saved);
    }).catch(() => {});
    return () => { cancelled = true; };
  }, [position]);

  // Replacing this timer on every progress event would keep it from firing.
  useEffect(() => {
    const timer = setInterval(() => {
      const value = speed.current;
      setSamples((prev) => value || prev.some(Boolean) ? [...prev.slice(1), value] : prev);
    }, 1000);
    return () => clearInterval(timer);
  }, []);

  function dock() {
    savePosition(null);
    setPosition(null);
    toggleButton.current.focus();
  }

  const eta = timeLeft(stats.etaSecs);
  const toggle = error ? 'Show log' : expanded ? 'Hide activity' : 'Show activity';
  const popLabel = 'Show speed in its own box';
  return (
    <>
      <div className="fs-status-bar" ref={bar}>
        <Button ref={toggleButton} className="fs-status-bar__toggle" aria-expanded={expanded} onClick={onToggle} aria-label={toggle}>
          <span role={error ? 'alert' : undefined} className={`fs-status-text${error ? ' fs-status-text--error' : ''}`} title={error ?? operation}>
            {error ?? operation}
          </span>
          <span className="fs-status-bar__center">
            {stats.runningFile && !position ? (
              <>
                <Rate label="Download" speed={stats.download} />
                <Rate label="Upload" speed={stats.upload} />
                <SpeedGraph samples={samples} />
                {stats.percent !== null && (
                  <span title={stats.bytes}>{stats.percent}%<span className="fs-speed-bytes">, {stats.bytes}</span></span>
                )}
                {eta && <span>{eta}</span>}
              </>
            ) : <span className="fs-conn-label-text" title={connection}>{connection}</span>}
          </span>
          <span className="fs-status-bar__right">
            <span>{active} active,</span>
            {failed > 0 && <span className="fs-status-bar__failed">{failed} failed,</span>}
            <span>{stats.waiting} waiting</span>
            <span title={toggle}><AppIcon name={expanded ? 'chevron-down' : 'chevron-right'} size={14} /></span>
          </span>
        </Button>
        {!position && (
          <IconButton className="fs-speed-button" title={popLabel} aria-label={popLabel} onClick={() => setPosition('new')}>
            <AppIcon name="maximize" size={16} />
          </IconButton>
        )}
      </div>
      {position && <SpeedBox initialPosition={position} bar={bar} stats={stats} samples={samples} onDock={dock} />}
    </>
  );
}
