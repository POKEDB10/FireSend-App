import { useLayoutEffect, useRef } from 'react';

/** A place for `node`, an element that keeps its content (and what is typed in it) while it moves between places. */
export default function Slot({ node, ...props }) {
  const ref = useRef(null);
  useLayoutEffect(() => { ref.current.append(node); }, [node]);
  return <div ref={ref} {...props} />;
}
