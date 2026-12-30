import { useEffect, useRef } from 'react';
import { listen } from '@tauri-apps/api/event';
import { decodePercent } from '../utils/connectionTarget.js';

/**
 * Parse a raw deep-link URL into a structured action.
 *
 * Three link families are recognized:
 *
 * 1. `firesend://` app links:
 *    firesend://focus
 *    firesend://connect?profile=<name|id>
 *    firesend://open?profile=<name|id>&path=<remote-path>
 *
 * 2. Raw SFTP/SSH endpoints (clickable directly from a browser):
 *    sftp://user@host:port/path
 *    ssh://user@host:port/path
 *    These carry an inline endpoint, so they connect directly — no saved
 *    profile lookup. A `path` segment after the authority opens that file.
 *
 * Returns `null` for anything unrecognized so callers can ignore noise.
 */
const MAX_LINK_LENGTH = 2048;
const FIRESEND_ACTIONS = new Set(['focus', 'connect', 'open']);
const hasControlChar = (text) => [...text].some((ch) => ch.charCodeAt(0) < 0x20 || ch.charCodeAt(0) === 0x7f);

export function parseDeepLinkUrl(rawUrl) {
  const value = String(rawUrl || '').trim();
  if (!value || value.length > MAX_LINK_LENGTH || hasControlChar(value)) return null;

  // Raw SFTP/SSH endpoint — the whole URL is the connection target.
  const endpointMatch = value.match(/^(sftp|ssh):(?:\/\/)?(.+)$/i);
  if (endpointMatch) {
    const fullEndpoint = `${endpointMatch[1].toLowerCase()}://${endpointMatch[2]}`;
    // Split an optional path (the first `/` after the authority) so `open`
    // can target a specific file. The authority is everything up to that `/`.
    const afterScheme = endpointMatch[2];
    const slashIndex = afterScheme.indexOf('/');
    const hasPath = slashIndex > 0 && afterScheme.includes('@');
    // Only treat the trailing part as a file path if there's a clear
    // user@host authority before it; otherwise it's just the host.
    const path = hasPath ? decodePercent(afterScheme.slice(slashIndex).replace(/^\/+/, '')) : '';
    if (hasControlChar(path)) return null;
    return {
      action: 'endpoint',
      scheme: endpointMatch[1].toLowerCase(),
      endpoint: fullEndpoint,
      path,
    };
  }

  // Accept both `firesend://host?query` and `firesend:host?query` forms —
  // some OS launchers strip the second slash.
  const match = value.match(/^firesend:(?:\/\/)?([^/?#]*)(?:\?([^#]*))?$/i);
  if (!match) return null;

  const action = match[1].toLowerCase() || 'focus';
  if (!FIRESEND_ACTIONS.has(action)) return null;
  const query = new URLSearchParams(match[2] || '');
  const profile = (query.get('profile') || '').trim();
  const path = (query.get('path') || '').trim();
  // Percent-encoding can smuggle control characters past the raw check.
  if (hasControlChar(profile) || hasControlChar(path)) return null;
  return { action, profile, path };
}

/**
 * Subscribe to `firesend://` deep-link arrivals and forward each one to
 * `onLink` as a parsed action object.
 *
 * Two arrival cases are covered:
 *  - **Cold start**: `getCurrent()` from the plugin reports URLs that launched
 *    the app. Read once on mount.
 *  - **Warm activation**: the Rust side re-emits each click as a
 *    `firesend://deep-link` event (see `src-tauri/src/deep_link.rs`).
 *
 * No-op outside of the Tauri runtime (plain web / `vite dev`), matching the
 * same `window.__TAURI_INTERNALS__` guard used by the editor window launcher.
 *
 * @param {(link: { action: string, profile: string, path: string, origin: 'cold'|'warm' }) => void} onLink
 */
export default function useDeepLink(onLink) {
  // Keep the latest callback without re-subscribing on every render.
  const onLinkRef = useRef(onLink);
  onLinkRef.current = onLink;

  useEffect(() => {
    if (typeof window === 'undefined' || !window.__TAURI_INTERNALS__) return undefined;

    let disposed = false;
    const unlisteners = [];

    // Warm: arrivals while the app is already running.
    listen('firesend://deep-link', (event) => {
      const url = event?.payload?.url;
      if (!url) return;
      const parsed = parseDeepLinkUrl(url);
      if (parsed) {
        onLinkRef.current?.({ ...parsed, origin: event?.payload?.origin === 'cold' ? 'cold' : 'warm' });
      }
    })
      .then((unlisten) => {
        if (disposed) {
          unlisten();
          return;
        }
        unlisteners.push(unlisten);
      })
      .catch(() => {
        // Plugin unavailable — silently ignore; the app still works.
      });

    // Cold start: app launched by a firesend:// link.
    import('@tauri-apps/plugin-deep-link')
      .then(({ getCurrent }) => getCurrent())
      .then((urls) => {
        if (disposed || !Array.isArray(urls)) return;
        for (const url of urls) {
          const parsed = parseDeepLinkUrl(url);
          if (parsed) onLinkRef.current?.({ ...parsed, origin: 'cold' });
        }
      })
      .catch(() => {
        // No deep-link payload on this launch — expected.
      });

    return () => {
      disposed = true;
      for (const unlisten of unlisteners) {
        try {
          unlisten();
        } catch {
          // no-op
        }
      }
    };
  }, []);
}
