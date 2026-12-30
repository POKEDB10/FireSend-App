import { useCallback } from 'react';

const STEP = 16;

/**
 * Dragging a bar between two regions, or moving it with the arrow keys. The size is always "size at the start + way of the pointer since then", so the
 * bar stays under the pointer: adding up single steps lost every step that came before the page had drawn the last one.
 *
 * @param {'x' | 'y'} axis
 * @param {'previous' | 'next'} sizes which neighbour gets the size
 * @param {(px: number, room: number) => void} onResize the wanted size, and the room both neighbours share
 * @param {() => void} onEnd once, on release or cancel, and after each key
 */
export function useSplitter(axis, sizes, onResize, onEnd) {
  const measure = useCallback((bar) => {
    const region = sizes === 'next' ? bar.nextElementSibling : bar.previousElementSibling;
    const side = axis === 'x' ? 'width' : 'height';
    const size = region.getBoundingClientRect()[side];
    const room = bar.parentElement.getBoundingClientRect()[side] - (axis === 'x' ? bar.getBoundingClientRect().width : 0);
    return { size, room };
  }, [axis, sizes]);

  // A bar that can be focused has to say where it stands, in percent.
  const onFocus = useCallback((event) => {
    const { size, room } = measure(event.currentTarget);
    event.currentTarget.setAttribute('aria-valuenow', String(room > 0 ? Math.round((size / room) * 100) : 0));
  }, [measure]);

  const onKeyDown = useCallback((event) => {
    const way = { x: { ArrowLeft: -1, ArrowRight: 1 }, y: { ArrowUp: -1, ArrowDown: 1 } }[axis][event.key];
    if (!way) return;
    event.preventDefault();
    const { size, room } = measure(event.currentTarget);
    onResize(size + STEP * (sizes === 'next' ? -way : way), room);
    onEnd();
    onFocus(event);
  }, [axis, measure, onEnd, onFocus, onResize, sizes]);

  const onPointerDown = useCallback((event) => {
    if (event.button !== 0) return;
    event.preventDefault();
    event.stopPropagation();
    const bar = event.currentTarget;
    const at = (e) => (axis === 'x' ? e.clientX : e.clientY);
    const { size, room } = measure(bar);
    const start = at(event);
    bar.setPointerCapture(event.pointerId);
    // The page's own mark: no transitions, and one cursor everywhere.
    const root = document.documentElement;
    root.setAttribute('data-dragging', '');
    root.setAttribute('data-drag-axis', axis);

    const move = (e) => {
      const way = at(e) - start;
      onResize(size + (sizes === 'next' ? -way : way), room);
    };
    const end = () => {
      bar.removeEventListener('pointermove', move);
      bar.removeEventListener('lostpointercapture', end);
      root.removeAttribute('data-dragging');
      root.removeAttribute('data-drag-axis');
      onEnd();
    };
    bar.addEventListener('pointermove', move);
    bar.addEventListener('lostpointercapture', end); // also after a release or a cancel
  }, [axis, measure, sizes, onResize, onEnd]);

  return { onFocus, onKeyDown, onPointerDown };
}
