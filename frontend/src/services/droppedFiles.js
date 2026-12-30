import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

let lastId = 0;

/**
 * The paths of files dropped from another program. The page only sees their names; on Windows WebView2 tells the app the
 * paths (`watch_dropped_files` in desktop_shell.rs) and the app sends them back. WebKitGTK shows no files at all, only the
 * type of a link list; there the app notes the paths while the files are over the window. Empty when they cannot be known.
 */
export async function droppedFilePaths(dataTransfer) {
  // Read before the first await: it is empty afterwards.
  const files = Array.from(dataTransfer?.files || []);
  const webview = window.chrome?.webview;
  if (!webview?.postMessageWithAdditionalObjects) {
    if (!hasFiles(dataTransfer)) return [];
    const answer = await invoke('dragged_file_paths').catch(() => null);
    return answer?.data ?? [];
  }
  if (!files.length) return [];
  lastId += 1;
  const id = lastId;
  let answer;
  const paths = new Promise((resolve) => { answer = resolve; });
  const unlisten = await listen('desktop:files-dropped', ({ payload }) => {
    if (payload.id === id) answer(payload.paths);
  });
  const timer = setTimeout(answer, 5000, []);
  try {
    // As text: the framework's own message handler fails on an object, and then the app's is never called.
    webview.postMessageWithAdditionalObjects(JSON.stringify({ firesendDropped: id }), files);
    return await paths;
  } finally {
    clearTimeout(timer);
    unlisten();
  }
}

function hasFiles(dataTransfer) {
  return ['Files', 'text/uri-list'].some((type) => Array.from(dataTransfer?.types || []).includes(type));
}

/** A file or link dropped where nothing takes it would open in place of the app. A link may go into a text field. */
export function refuseStrayFileDrops() {
  for (const type of ['dragover', 'drop']) {
    window.addEventListener(type, (event) => {
      if (event.defaultPrevented || !hasFiles(event.dataTransfer)) return;
      if (!event.dataTransfer.types.includes('Files') && event.target.closest?.('input, textarea, [contenteditable]')) return;
      event.preventDefault();
      event.dataTransfer.dropEffect = 'none';
    });
  }
}
