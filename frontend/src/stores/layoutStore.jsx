import { createContext, useCallback, useContext, useEffect, useMemo, useReducer, useRef } from 'react';

// ─── Defaults & Constants ─────────────────────────────────────────────────────

export const DEFAULT_LAYOUT = {
  sidebarWidth: 240,       // always open on launch — user needs to connect first
  workbenchSplitRatio: 0.5, // 50/50 default split
  bottomDockHeight: 240,   // tall enough to show ~7 log lines
  localTreeRatio: 0.2,     // the lists need the room
  remoteTreeRatio: 0.2,
  localTreeCollapsed: false,
  remoteTreeCollapsed: false,
  // Legacy drawer keys — kept for backward-compat settings reads but not rendered
  utilityDrawerWidth: 340,
  utilityDrawerCollapsed: true,
};

export const CONSTRAINTS = {
  sidebarMin: 180,
  sidebarMax: 1200,
  sidebarMaxRatio: 0.60,
  drawerMin: 280,
  drawerMax: 600,
  drawerMaxRatio: 0.30,
  workbenchMinWidth: 400,
  paneMinWidth: 280,
  dockMin: 120,   // tabs, buttons and two rows
  dockMax: 2000,
  dockMaxRatio: 0.75,
  listsMinHeight: 330, // left for the file lists on a low window
  treeMinPx: 64,
  treeMaxRatio: 0.60,
  splitterPx: 4,
};

// ─── Pure Helpers ─────────────────────────────────────────────────────────────

function clamp(value, min, max) {
  return Math.max(min, Math.min(max, value));
}

// ─── validateLayout ───────────────────────────────────────────────────────────
// Pure function — called after every drag-end, window resize, and settings load.
// Never mutates the input. Returns a fully-constrained copy.

/**
 * @param {typeof DEFAULT_LAYOUT} layout
 * @param {number} windowWidth
 * @param {number} windowHeight
 * @param {number} chromeHeight
 * @param {boolean} sidebarShown false: the width is kept, but the lists have the whole window
 * @returns {{ layout: typeof DEFAULT_LAYOUT, tooNarrow: boolean }}
 */
export function validateLayout(layout, windowWidth, windowHeight, chromeHeight, sidebarShown = true) {
  const next = { ...layout };
  let tooNarrow = false;

  // Rule 1 — Sidebar
  if (Number(next.sidebarWidth) <= 0) {
    next.sidebarWidth = 0;
  } else {
    next.sidebarWidth = clamp(
      next.sidebarWidth,
      CONSTRAINTS.sidebarMin,
      Math.min(CONSTRAINTS.sidebarMax, windowWidth * CONSTRAINTS.sidebarMaxRatio,
        Math.max(CONSTRAINTS.sidebarMin, windowWidth - 2 * CONSTRAINTS.paneMinWidth - 2 * CONSTRAINTS.splitterPx)),
    );
  }

  // Rule 2 — Legacy drawer values (drawer UI is currently disabled)
  next.utilityDrawerWidth = clamp(
    next.utilityDrawerWidth,
    CONSTRAINTS.drawerMin,
    Math.min(CONSTRAINTS.drawerMax, windowWidth * CONSTRAINTS.drawerMaxRatio),
  );
  next.utilityDrawerCollapsed = true;

  // Rule 3 — Workbench available width
  const sidebarSplitter = next.sidebarWidth > 0 ? CONSTRAINTS.splitterPx : 0;
  let workbenchAvail = windowWidth - next.sidebarWidth - sidebarSplitter;

  if (workbenchAvail < CONSTRAINTS.workbenchMinWidth) {
    if (next.sidebarWidth > 0) {
      next.sidebarWidth = CONSTRAINTS.sidebarMin;
      workbenchAvail = windowWidth - next.sidebarWidth - sidebarSplitter;
    }
  }

  if (workbenchAvail < CONSTRAINTS.workbenchMinWidth) {
    if (next.sidebarWidth > 0) {
      next.sidebarWidth = 0;
      workbenchAvail = windowWidth - sidebarSplitter;
    }
  }

  if (!sidebarShown) workbenchAvail = windowWidth;

  if (workbenchAvail < CONSTRAINTS.workbenchMinWidth) {
    tooNarrow = true;
  }

  // Rule 4 — Workbench split ratio
  if (workbenchAvail > 0 && !tooNarrow) {
    const minRatio = CONSTRAINTS.paneMinWidth / workbenchAvail;
    const maxRatio = (workbenchAvail - CONSTRAINTS.paneMinWidth) / workbenchAvail;
    next.workbenchSplitRatio = clamp(next.workbenchSplitRatio, minRatio, maxRatio);
  }

  // Rule 5 — Dock height
  const mainAreaHeight = windowHeight - chromeHeight;
  if (mainAreaHeight > 0) {
    if (Number(next.bottomDockHeight) <= 0) {
      next.bottomDockHeight = 0;
    } else {
      next.bottomDockHeight = clamp(
        next.bottomDockHeight,
        CONSTRAINTS.dockMin,
        Math.max(CONSTRAINTS.dockMin, Math.min(
          CONSTRAINTS.dockMax, mainAreaHeight * CONSTRAINTS.dockMaxRatio, mainAreaHeight - CONSTRAINTS.listsMinHeight,
        )),
      );
    }
  }

  // Rule 6 — Tree ratios (per pane)
  const paneHeight = mainAreaHeight - next.bottomDockHeight;
  if (paneHeight > 0) {
    const treeMinRatio = CONSTRAINTS.treeMinPx / paneHeight;

    if (!next.localTreeCollapsed) {
      next.localTreeRatio = clamp(next.localTreeRatio, treeMinRatio, CONSTRAINTS.treeMaxRatio);
    }

    if (!next.remoteTreeCollapsed) {
      next.remoteTreeRatio = clamp(next.remoteTreeRatio, treeMinRatio, CONSTRAINTS.treeMaxRatio);
    }
  }

  return { layout: next, tooNarrow };
}

// ─── CSS Custom Property Updater ──────────────────────────────────────────────

/**
 * Write layout dimensions into CSS custom properties on :root so grid
 * definitions can reference them without scattering inline styles.
 *
 * @param {typeof DEFAULT_LAYOUT} layout
 * @param {boolean} tooNarrow
 */
export function applyCSSVars(layout, tooNarrow) {
  const root = document.documentElement.style;
  root.setProperty('--fs-sidebar-width', `${layout.sidebarWidth}px`);
  root.setProperty('--fs-drawer-width', '0px');
  root.setProperty('--fs-dock-height', `${layout.bottomDockHeight}px`);
  // In percent: fractions that add up to less than 1 leave the rest of the row empty.
  root.setProperty('--fs-local-share', `${layout.workbenchSplitRatio * 100}fr`);
  root.setProperty('--fs-remote-share', `${100 - layout.workbenchSplitRatio * 100}fr`);
  root.setProperty('--fs-local-tree-ratio', layout.localTreeCollapsed ? '0' : `${layout.localTreeRatio}`);
  root.setProperty('--fs-remote-tree-ratio', layout.remoteTreeCollapsed ? '0' : `${layout.remoteTreeRatio}`);
  root.setProperty('--fs-too-narrow', tooNarrow ? '1' : '0');
}

// ─── Reducer ──────────────────────────────────────────────────────────────────

function layoutReducer(state, action) {
  switch (action.type) {
    case 'SET_LAYOUT':
      return { ...state, ...action.payload };
    case 'VALIDATE': {
      const { windowWidth, windowHeight, chromeHeight, sidebarShown } = action.payload;
      const { layout: validated, tooNarrow } = validateLayout(
        state,
        windowWidth,
        windowHeight,
        chromeHeight,
        sidebarShown,
      );
      return { ...validated, _tooNarrow: tooNarrow };
    }
    default:
      return state;
  }
}

// ─── React Context ────────────────────────────────────────────────────────────

const LayoutContext = createContext(null);

/**
 * @param {{
 *   initialLayout: typeof DEFAULT_LAYOUT,
 *   onPersist?: (layout: typeof DEFAULT_LAYOUT) => void,
 *   children: React.ReactNode,
 * }} props
 *
 * `onPersist` — if provided, called with debounce after each validate() so
 * window-resize clamping is written back before the next app launch.
 * This fixes the "has to reconfigure every resize" bug.
 */
export function LayoutProvider({ initialLayout, onPersist, children }) {
  const [layout, dispatch] = useReducer(layoutReducer, {
    ...DEFAULT_LAYOUT,
    ...initialLayout,
    _tooNarrow: false,
  });

  const layoutRef = useRef(layout);
  layoutRef.current = layout;

  // Debounced auto-persist after validate() so resize-clamped values are saved.
  const persistTimerRef = useRef(0);
  const schedulePersist = useCallback(() => {
    if (!onPersist) return;
    if (persistTimerRef.current) clearTimeout(persistTimerRef.current);
    persistTimerRef.current = setTimeout(() => {
      persistTimerRef.current = 0;
      // What holds now, not at the call: a bar may have been dragged since. The internal flag is not stored.
      const { _tooNarrow, ...toSave } = layoutRef.current;
      onPersist(toSave);
    }, 800); // 800ms debounce — rapid resize won't spam the backend
  }, [onPersist]);

  const setLayout = useCallback((partial) => {
    dispatch({ type: 'SET_LAYOUT', payload: partial });
  }, []);

  const roomRef = useRef([]);
  const draggedRef = useRef(null);
  // While a splitter moves only the CSS sizes change, so it keeps up with the pointer whatever the lists hold.
  const dragLayout = useCallback((partial) => {
    const { layout: next, tooNarrow } = validateLayout({ ...layoutRef.current, ...partial }, ...roomRef.current);
    draggedRef.current = Object.fromEntries(Object.keys(partial).map((key) => [key, next[key]]));
    applyCSSVars(roomRef.current[3] === false ? { ...next, sidebarWidth: 0 } : next, tooNarrow);
  }, []);
  const endDrag = useCallback(() => {
    if (!draggedRef.current) return;
    setLayout(draggedRef.current);
    onPersist?.(draggedRef.current);
    draggedRef.current = null;
  }, [onPersist, setLayout]);

  const validate = useCallback((windowWidth, windowHeight, chromeHeight, sidebarShown) => {
    roomRef.current = [windowWidth, windowHeight, chromeHeight, sidebarShown];
    dispatch({ type: 'VALIDATE', payload: { windowWidth, windowHeight, chromeHeight, sidebarShown } });
    schedulePersist();
  }, [schedulePersist]);

  // Cleanup debounce timer on unmount
  useEffect(() => () => {
    if (persistTimerRef.current) clearTimeout(persistTimerRef.current);
  }, []);

  const value = useMemo(() => ({
    layout,
    layoutRef,
    setLayout,
    validate,
    dragLayout,
    endDrag,
    tooNarrow: !!layout._tooNarrow,
  }), [layout, setLayout, validate, dragLayout, endDrag]);

  return (
    <LayoutContext.Provider value={value}>
      {children}
    </LayoutContext.Provider>
  );
}

export function useLayout() {
  const ctx = useContext(LayoutContext);
  if (!ctx) {
    throw new Error('useLayout must be used within a LayoutProvider');
  }
  return ctx;
}
