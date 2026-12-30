import { useSplitter } from '../../hooks/useSplitter.js';

/**
 * A thin bar between two regions of the layout; the one before it (or after it, `sizes="next"`) gets its size.
 *
 * @param {{ label: string, axis: 'x' | 'y', sizes?: 'previous' | 'next', onResize: (px: number, room: number) => void, onEnd: () => void }} props
 */
export default function Splitter({ label, axis, sizes = 'previous', onResize, onEnd }) {
  const handlers = useSplitter(axis, sizes, onResize, onEnd);
  return <div className={`fs-splitter fs-splitter--${axis === 'x' ? 'vertical' : 'horizontal'}`}
    role="separator" tabIndex={0} aria-label={label} aria-orientation={axis === 'x' ? 'vertical' : 'horizontal'} aria-valuenow={50} {...handlers} />;
}
