import { useEffect, useRef } from 'react';

// Keyboard behaviour shared by the app's dialogs: focus moves into the dialog when it opens, Tab and Shift+Tab stay
// inside it (unless `trap` is false: a page under the top bar), Escape closes it, and focus goes back to where it was.
export const FOCUSABLE_SELECTOR = [
  'button:not([disabled])',
  '[href]',
  'input:not([disabled])',
  'select:not([disabled])',
  'textarea:not([disabled])',
  '[tabindex]:not([tabindex="-1"])',
].join(',');

export function nextFocusable(container, backwards = false) {
  if (!container) return null;
  const items = Array.from(container.querySelectorAll(FOCUSABLE_SELECTOR)).filter((node) => {
    if (!(node instanceof HTMLElement)) return false;
    return !node.hasAttribute('disabled') && node.tabIndex !== -1;
  });
  if (items.length === 0) return null;

  const activeIndex = items.indexOf(document.activeElement);
  if (activeIndex === -1) {
    return backwards ? items[items.length - 1] : items[0];
  }
  const offset = backwards ? -1 : 1;
  return items[(activeIndex + offset + items.length) % items.length];
}

// Open dialogs, newest last: only the top one answers Tab and Escape.
const openPanels = [];

export function useModalFocus(panelRef, { open = true, trap = true, onEscape } = {}) {
  const onEscapeRef = useRef(onEscape);
  onEscapeRef.current = onEscape;
  // Read where focus is while rendering the opening: an autoFocus field inside the dialog takes it before effects run.
  const wasOpenRef = useRef(false);
  const returnFocusRef = useRef(null);
  if (open && !wasOpenRef.current) {
    returnFocusRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  }
  wasOpenRef.current = open;

  useEffect(() => {
    if (!open) return undefined;
    const previous = returnFocusRef.current;
    openPanels.push(panelRef);
    const timer = window.setTimeout(() => {
      const panel = panelRef.current;
      if (!panel || panel.contains(document.activeElement)) return;
      nextFocusable(panel)?.focus();
      // Not the X in the corner: Enter would close what was just opened.
      if (/^close/i.test(document.activeElement?.getAttribute('aria-label') || '')) nextFocusable(panel)?.focus();
    }, 0);
    const onKeyDown = (event) => {
      // A dialog shown above this one (or the app dialog, which handles its own keys) goes first.
      if (event.defaultPrevented || openPanels[openPanels.length - 1] !== panelRef) return;
      const panel = panelRef.current;
      if (!panel) return;
      if (event.key === 'Escape' && onEscapeRef.current) {
        event.preventDefault();
        onEscapeRef.current();
      } else if (trap && event.key === 'Tab') {
        event.preventDefault();
        nextFocusable(panel, event.shiftKey)?.focus();
      }
    };
    document.addEventListener('keydown', onKeyDown);
    return () => {
      window.clearTimeout(timer);
      document.removeEventListener('keydown', onKeyDown);
      openPanels.splice(openPanels.indexOf(panelRef), 1);
      previous?.focus?.();
    };
  }, [open, panelRef, trap]);
}
