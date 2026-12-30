import { describe, it, expect, beforeEach } from 'vitest';
import { validateLayout, CONSTRAINTS } from '../stores/layoutStore.jsx';
import { sanitizeLayout } from '../services/layoutPersistence.js';
import { useStatsStore } from '../stores/statsStore.js';

describe('Layout Store & Persistence Constraints', () => {
  it('allows sidebar width to expand up to 60% of window and 1200px', () => {
    expect(CONSTRAINTS.sidebarMaxRatio).toBe(0.60);
    expect(CONSTRAINTS.sidebarMax).toBe(1200);

    const windowWidth = 1920;
    const windowHeight = 1080;
    const chromeHeight = 42;

    const requestedLayout = {
      sidebarWidth: 960, // 50% of 1920
      workbenchSplitRatio: 0.5,
      utilityDrawerWidth: 320,
      utilityDrawerCollapsed: true,
      bottomDockHeight: 240,
      localTreeRatio: 0.3,
      remoteTreeRatio: 0.3,
      localTreeCollapsed: false,
      remoteTreeCollapsed: false,
    };

    const { layout, tooNarrow } = validateLayout(requestedLayout, windowWidth, windowHeight, chromeHeight);
    expect(tooNarrow).toBe(false);
    expect(layout.sidebarWidth).toBe(960);
  });

  it('sanitizes and preserves wide sidebar widths across restarts up to 1200px', () => {
    const persisted = sanitizeLayout({
      sidebarWidth: 800,
      workbenchSplitRatio: 0.5,
      bottomDockHeight: 300,
    });

    expect(persisted.sidebarWidth).toBe(800);
    expect(persisted.workbenchSplitRatio).toBe(0.5);
  });

  // The backend sends null for what was never stored; it was read as 0, so both panes started at their smallest size.
  it('a first start gets the default split and tree sizes', () => {
    const nothing = { sidebarWidth: null, bottomDockHeight: null, workbenchSplitRatio: null, localTreeRatio: null, remoteTreeRatio: null };
    expect(sanitizeLayout(nothing)).toMatchObject({ workbenchSplitRatio: 0.5, localTreeRatio: 0.2, remoteTreeRatio: 0.2, sidebarWidth: 240, bottomDockHeight: 240 });
    expect(validateLayout(sanitizeLayout(nothing), 1184, 736, 42).layout.workbenchSplitRatio).toBe(0.5);
  });

  it('a wide panel leaves room for both lists, and a closed one does not hold them back', () => {
    const wide = { ...sanitizeLayout({}), sidebarWidth: 480, workbenchSplitRatio: 0.7 };
    const open = validateLayout(wide, 820, 540, 42);
    expect(820 - open.layout.sidebarWidth - 8).toBeGreaterThanOrEqual(560);
    expect(open.tooNarrow).toBe(false);
    expect(validateLayout(wide, 1100, 736, 42).layout.workbenchSplitRatio).toBeLessThan(0.6);
    expect(validateLayout(wide, 1100, 736, 42, false).layout).toMatchObject({ sidebarWidth: 480, workbenchSplitRatio: 0.7 });
  });

  it('a pane never gets narrower than its content allows', () => {
    const { layout } = validateLayout({ ...sanitizeLayout({}), workbenchSplitRatio: 0.01 }, 1184, 736, 42);
    expect(layout.workbenchSplitRatio * (1184 - 240 - 4)).toBeCloseTo(280);
  });
});

describe('Continuous Stats Store', () => {
  beforeEach(() => {
    useStatsStore.setState({
      samples: [],
      latestSample: null,
      peakUpload: 0,
      peakDownload: 0,
    });
  });

  it('buffers rolling samples and computes peak metrics continuously', () => {
    const store = useStatsStore.getState();

    store.addSample({
      timestamp: 1000,
      uploadSpeed: 500000,
      downloadSpeed: 1200000,
      activeTransfers: 2,
    });

    store.addSample({
      timestamp: 2000,
      uploadSpeed: 900000,
      downloadSpeed: 400000,
      activeTransfers: 3,
    });

    const state = useStatsStore.getState();
    expect(state.samples.length).toBe(2);
    expect(state.latestSample.uploadSpeed).toBe(900000);
    expect(state.peakUpload).toBe(900000);
    expect(state.peakDownload).toBe(1200000);
  });
});
