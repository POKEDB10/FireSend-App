import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { useModalFocus } from '../../hooks/useModalFocus.js';
import { Button } from '../ui/Button.jsx';

export const TOUR_STEPS = [
  {
    anchor: 'servers-sidebar',
    title: 'Your servers',
    body: 'Add a server here, or pick a saved one and press Connect. Passwords go to your system keychain, not to a file.',
  },
  {
    anchor: 'local-pane',
    title: 'This computer',
    body: 'Files on this PC. Drag files from here onto the server side to upload them.',
  },
  {
    anchor: 'remote-pane',
    title: 'The server',
    shortBody: 'Files on the connected server. Drag them to the left to download, or right-click a file to rename or delete it.',
    body: 'Files on the connected server. Drag them to the left to download, or right-click a file for rename, delete, zip and more.',
  },
  {
    anchor: 'bottom-dock',
    title: 'Transfers',
    body: 'Every upload and download shows here with its speed. Pause, resume or retry; an interrupted transfer picks up where it stopped.',
  },
  {
    anchor: 'view-nav',
    title: 'Settings and stats',
    body: "Change how FireSend works, or see the speed of this session's transfers.",
  },
  {
    anchor: 'quick-command',
    title: 'Quick actions',
    shortBody: 'Press Ctrl+K and type to connect or jump to a folder.',
    body: 'Press Ctrl+K and type to connect, jump to a folder or open the terminal.',
  },
];

const GAP = 12;
const SPOTLIGHT_PADDING = 6;

function positionCard(card, rect) {
  const { innerWidth, innerHeight } = window;
  const { offsetWidth: width, offsetHeight: height } = card;
  const centeredX = rect.left + (rect.width - width) / 2;
  const centeredY = rect.top + (rect.height - height) / 2;
  const positions = [
    { room: innerWidth - rect.right, left: rect.right + GAP, top: centeredY },
    { room: rect.left, left: rect.left - width - GAP, top: centeredY },
    { room: innerHeight - rect.bottom, left: centeredX, top: rect.bottom + GAP },
    { room: rect.top, left: centeredX, top: rect.top - height - GAP },
  ];
  const { left, top } = positions.reduce((best, side) => side.room > best.room ? side : best);

  card.style.left = `${Math.max(GAP, Math.min(left, innerWidth - width - GAP))}px`;
  card.style.top = `${Math.max(GAP, Math.min(top, innerHeight - height - GAP))}px`;
}

function OpenTour({ sftp, onClose }) {
  const [steps, setSteps] = useState(null);
  const [selectedAnchor, setSelectedAnchor] = useState(TOUR_STEPS[0].anchor);
  const index = Math.max(0, steps?.findIndex((step) => step.anchor === selectedAnchor) ?? 0);
  const step = steps?.[index];
  const anchor = step?.anchor;
  const rect = step?.rect;
  const panelRef = useRef(null);
  const titleId = useId();

  const endTour = () => {
    try {
      window.localStorage.setItem('firesend.tour.done.v1', '1');
    } catch {
      // The tour still closes when storage is unavailable.
    }
    onClose();
  };
  useModalFocus(panelRef, { open: Boolean(step), onEscape: endTour });

  useLayoutEffect(() => {
    const targets = TOUR_STEPS.map((step) => ({
      ...step,
      target: document.querySelector(`[data-tour="${step.anchor}"]`),
    }));
    const measure = () => {
      setSteps(targets
        .map(({ target, ...step }) => ({ ...step, rect: target?.getBoundingClientRect() }))
        .filter(({ rect }) => rect?.width && rect.height));
    };

    measure();
    window.addEventListener('resize', measure);
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(measure);
    targets.forEach(({ target }) => { if (target) observer?.observe(target); });
    return () => {
      window.removeEventListener('resize', measure);
      observer?.disconnect();
    };
  }, []);

  useLayoutEffect(() => {
    if (rect && panelRef.current) positionCard(panelRef.current, rect);
  }, [rect]);

  useLayoutEffect(() => {
    if (anchor) panelRef.current?.focus();
  }, [anchor]);

  useEffect(() => {
    if (steps?.length === 0) onClose();
  }, [steps, onClose]);

  if (!step) return null;

  const last = index === steps.length - 1;
  const next = () => {
    if (last) endTour();
    else setSelectedAnchor(steps[index + 1].anchor);
  };
  const back = () => {
    if (index > 0) setSelectedAnchor(steps[index - 1].anchor);
  };
  const handleKeyDown = (event) => {
    if (event.key === 'ArrowRight') {
      event.preventDefault();
      next();
    } else if (event.key === 'ArrowLeft') {
      event.preventDefault();
      back();
    }
  };

  return createPortal(
    <div className="fs-tour-layer">
      <div
        className="fs-tour-spotlight"
        aria-hidden="true"
        style={{
          top: rect.top - SPOTLIGHT_PADDING,
          left: rect.left - SPOTLIGHT_PADDING,
          width: rect.width + SPOTLIGHT_PADDING * 2,
          height: rect.height + SPOTLIGHT_PADDING * 2,
        }}
      />
      <section
        key={anchor}
        ref={panelRef}
        className="fs-tour-card"
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        onKeyDown={handleKeyDown}
      >
        <h2 id={titleId} className="fs-tour-title">{step.title}</h2>
        <p className="fs-tour-body">{sftp ? step.body : step.shortBody || step.body}</p>
        <footer className="fs-tour-footer">
          <span className="fs-tour-count">{index + 1} of {steps.length}</span>
          <Button className="fs-tour-end" onClick={endTour}>End tour</Button>
          {index > 0 && <Button variant="viewer" onClick={back}>Back</Button>}
          <Button variant="viewer" tone="primary" onClick={next}>{last ? 'Done' : 'Next'}</Button>
        </footer>
      </section>
    </div>,
    document.body,
  );
}

export default function Tour({ sftp = true, open, onClose }) {
  return open ? <OpenTour sftp={sftp} onClose={onClose} /> : null;
}
