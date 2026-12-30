import { useEffect, useState } from 'react';

/** No room for a folder tree of one row above the files. */
export const LOW_WINDOW = '(max-height: 620px)';

/** Whether a CSS media query matches now; for what should not even be there, not only be hidden. */
export function useMedia(text) {
  const [matches, setMatches] = useState(() => window.matchMedia?.(text)?.matches ?? false);
  useEffect(() => {
    const query = window.matchMedia?.(text);
    const update = () => setMatches(query.matches);
    query?.addEventListener?.('change', update);
    return () => query?.removeEventListener?.('change', update);
  }, [text]);
  return matches;
}
