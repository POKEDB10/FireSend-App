/**
 * Global in-memory drag & drop manager for FireSend.
 * Guarantees 100% reliable cross-pane transfers between LocalBrowser and FileBrowser
 * even if WebView/OS strips custom dataTransfer MIME types.
 */

let activeDrag = null;
let clearTimer = null;

export const dragDropStore = {
  /**
   * Start a local file drag (dragging from LocalBrowser to FileBrowser)
   * @param {string[]} paths - Absolute local file/folder paths
   * @param {string} originPath - Local directory where drag originated
   */
  startLocalDrag(paths, originPath = '') {
    if (clearTimer) {
      clearTimeout(clearTimer);
      clearTimer = null;
    }
    activeDrag = {
      type: 'local',
      paths: Array.isArray(paths) ? paths.filter(Boolean) : [],
      originPath: String(originPath || ''),
      startedAt: Date.now(),
    };
  },

  /**
   * Start a remote file drag (dragging from FileBrowser to LocalBrowser)
   * @param {string[]} paths - Remote file/folder paths (e.g. /var/www/html/file.txt)
   * @param {string} originPath - Remote directory where drag originated
   */
  startRemoteDrag(paths, originPath = '') {
    if (clearTimer) {
      clearTimeout(clearTimer);
      clearTimer = null;
    }
    activeDrag = {
      type: 'remote',
      paths: Array.isArray(paths) ? paths.filter(Boolean) : [],
      originPath: String(originPath || ''),
      startedAt: Date.now(),
    };
  },

  /**
   * Get active drag payload.
   * Auto-expires after 60 seconds to prevent stale drag state.
   */
  getActiveDrag() {
    if (!activeDrag) return null;
    if (Date.now() - activeDrag.startedAt > 60000) {
      activeDrag = null;
      return null;
    }
    return activeDrag;
  },

  /**
   * Clear active drag state with a short grace period (800ms)
   * so drop handlers on the target pane (which may fire concurrently or after dragend in WebView2)
   * can still read the in-memory drag payload.
   */
  clearDrag() {
    if (clearTimer) clearTimeout(clearTimer);
    clearTimer = setTimeout(() => {
      activeDrag = null;
      clearTimer = null;
    }, 800);
  },

  /**
   * Immediately clear active drag state (called after drop has successfully consumed payload).
   */
  clearDragImmediately() {
    if (clearTimer) {
      clearTimeout(clearTimer);
      clearTimer = null;
    }
    activeDrag = null;
  },

  /**
   * Check if a drag is currently active
   */
  isDragging() {
    return !!this.getActiveDrag();
  },
};

export default dragDropStore;
