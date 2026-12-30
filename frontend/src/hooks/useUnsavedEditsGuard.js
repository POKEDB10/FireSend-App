import { useEffect, useRef } from 'react';
import { getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow';

/** Closing or quitting the app asks about unsaved text in this window first; `askToClose` resolves true when it is dealt with. */
export function useUnsavedEditsGuard(client, unsaved, askToClose) {
  const askRef = useRef(askToClose);
  askRef.current = askToClose;

  useEffect(() => {
    client.system?.editorUnsaved?.(unsaved)?.catch?.(() => {});
  }, [client, unsaved]);

  useEffect(() => {
    if (!unsaved) return undefined;
    let stopped = false;
    let unlisten;
    getCurrentWebviewWindow().listen('desktop:unsaved-edits', async () => {
      // The app asks once per report; a second click on X must not end it while the question is on screen.
      client.system.editorUnsaved(true).catch(() => {});
      if (await askRef.current()) client.system.quit().catch(() => {});
    }).then((off) => {
      if (stopped) off();
      else unlisten = off;
    }).catch(() => {});
    return () => {
      stopped = true;
      unlisten?.();
    };
  }, [client, unsaved]);
}
