import { useCallback, useEffect, useRef } from 'react';

const TAKES_KEYS = 'input:not([type="checkbox"]), textarea, select, [contenteditable="true"], [aria-modal="true"]';

/**
 * The Delete key for one file list. Both lists can have a selection, so the key belongs to the one last clicked.
 * Put the returned handler on the list's root as `onPointerDownCapture`; it also sees clicks in the list's own menus.
 */
export function useDeleteKey(enabled, onDelete) {
  const inUse = useRef(false);
  useEffect(() => {
    const leave = () => { inUse.current = false; };
    window.addEventListener('pointerdown', leave, true); // runs before React's handler on the list
    return () => window.removeEventListener('pointerdown', leave, true);
  }, []);
  useEffect(() => {
    const press = (event) => {
      if (event.key !== 'Delete' || event.repeat || !enabled || !inUse.current) return;
      if (document.activeElement?.closest(TAKES_KEYS)) return;
      event.preventDefault();
      onDelete();
    };
    window.addEventListener('keydown', press);
    return () => window.removeEventListener('keydown', press);
  }, [enabled, onDelete]);
  return useCallback(() => { inUse.current = true; }, []);
}
