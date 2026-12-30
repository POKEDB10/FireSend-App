export const GLOBAL_CONTEXT_MENU_EVENT = 'firesend:context-menu-open';

export function clampFloatingPanelPosition(x, y, { width = 260, height = 360, margin = 8 } = {}) {
  if (typeof window === 'undefined') {
    return { x, y };
  }

  const viewportWidth = Math.max(0, window.innerWidth || 0);
  const viewportHeight = Math.max(0, window.innerHeight || 0);
  return {
    x: Math.max(margin, Math.min(Number(x) || margin, viewportWidth - width - margin)),
    y: Math.max(margin, Math.min(Number(y) || margin, viewportHeight - height - margin)),
  };
}

// Opening clamps with an estimated size; once the panel is in the page, clamp it again with its measured size.
export function clampPanelToViewport(el) {
  if (!el) return;
  const rect = el.getBoundingClientRect();
  const next = clampFloatingPanelPosition(rect.left, rect.top, { width: rect.width, height: rect.height });
  el.style.left = `${next.x}px`;
  el.style.top = `${next.y}px`;
}

export function announceGlobalContextMenu(ownerId) {
  if (typeof window === 'undefined') return;
  window.dispatchEvent(new CustomEvent(GLOBAL_CONTEXT_MENU_EVENT, { detail: { ownerId } }));
}

/** A column that is gone in a file list narrower than `room` px (Type: 480), so the names keep the space. */
export const typeColumn = (width, room = 480) => `clamp(0px, (100cqw - ${room}px) * 99, ${width}px)`;

/** The Modified column: wide enough for a date with its time, or not there. */
export const dateColumn = (width) => `clamp(0px, (100cqw - 340px) * 99, clamp(118px, 34cqw, ${width}px))`;
