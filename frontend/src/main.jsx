// Global polyfill: Ensure JSON.stringify never throws "Do not know how to serialize a BigInt"
if (typeof BigInt !== 'undefined' && typeof BigInt.prototype.toJSON !== 'function') {
  BigInt.prototype.toJSON = function () {
    return Number(this);
  };
}

import { useCallback, useEffect, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import './styles/tokens.css';
import './index.css';
import './ui-animations.css';
import { createAppClient } from './client/appClient.js';
import { DialogProvider, useDialogs } from './dialogs/DialogProvider.jsx';
import { askToTrustKey } from './dialogs/askToTrustKey.jsx';
import { openRemoteFile } from './services/openRemoteFile.js';
import { lastServer, reconnectLast, rememberServer } from './services/lastServer.js';
import { applyPerformancePrefs, listenPerformancePrefs, readPerformancePrefs } from './services/performancePrefs.js';
import { runDesktopUpdateCheck } from './updates/desktopUpdater.js';
import useDeepLink from './hooks/useDeepLink.js';
import { parseConnectionTarget } from './utils/connectionTarget.js';
import { isSftp } from './utils/serverType';
import App from './App.jsx';
import AppRecoveryBoundary from './components/AppRecoveryBoundary.jsx';
import FirstRunSetup, { isFreshInstall } from './components/onboarding/FirstRunSetup.jsx';
import { clearStoredLayout } from './services/layoutReset.js';
import { refuseStrayFileDrops } from './services/droppedFiles.js';
import {
  applyThemeTokens,
  getStoredActiveThemeId,
  getStoredDensity,
  resolveTheme,
  resolveThemeId,
  setActiveTheme,
  SYSTEM_THEME_ID,
  watchSystemTheme,
} from './theme/themeEngine.js';

// Apply initial tokens immediately before first paint
if (typeof window !== 'undefined') {
  applyThemeTokens(getStoredActiveThemeId(), getStoredDensity());
}

// DEBUG: Surface JS errors to the boot marker since CSP blocks inline scripts.
// This runs inside the module bundle so it's allowed by script-src 'self'.
{
  const showBootError = (label, error) => {
    const msg = `[${label}] ${error?.message || error || 'unknown'}`;
    const marker = document.getElementById('fs-html-boot');
    if (marker) {
      marker.textContent = `JS: ${msg}`;
      marker.style.background = '#3a2020';
      marker.style.borderColor = '#7a3a3a';
      marker.style.color = '#f1f1f1';
      marker.style.maxWidth = '90vw';
      marker.style.wordBreak = 'break-word';
      marker.style.whiteSpace = 'pre-wrap';
      marker.style.fontSize = '11px';
      marker.style.maxHeight = '40vh';
      marker.style.overflow = 'auto';
    }
    // Also update the document title for easy extraction
    document.title = `ERR: ${msg}`;
    console.error('[fs-boot-diag]', label, error);
  };
  window.addEventListener('error', (event) => {
    showBootError('error', event?.error || event?.message);
  });
  window.addEventListener('unhandledrejection', (event) => {
    showBootError('rejection', event?.reason);
  });
}

refuseStrayFileDrops();

// PERF: Single QueryClient instance — shared across all components via context.
// staleTime: 30s keeps SFTP directory listings fresh without redundant IPC calls.
// refetchOnWindowFocus: true catches session resumes and reconnects.
const queryClient = new QueryClient({
  defaultOptions: {
    queries: {
      staleTime: 30_000,
      refetchOnWindowFocus: true,
      retry: 2,
      retryDelay: (attemptIndex) => Math.min(1000 * 2 ** attemptIndex, 10_000),
    },
  },
});

const STARTUP_WATCHDOG_MS = 6000;

const sentryDsn = import.meta.env.VITE_SENTRY_DSN;
if (sentryDsn) {
  // Load Sentry lazily so startup never hard-fails on SDK/runtime issues.
  import('@sentry/react')
    .then((Sentry) => {
      Sentry.init({
        dsn: sentryDsn,
        environment: import.meta.env.MODE || 'production',
        release: import.meta.env.VITE_APP_VERSION || undefined,
        tracesSampleRate: Number(import.meta.env.VITE_SENTRY_TRACES_SAMPLE_RATE || 0),
      });
    })
    .catch((error) => {
      console.warn('Sentry init skipped:', error);
    });
}

function escapeHtml(value) {
  return String(value ?? '')
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#39;');
}

function clearStartupMountedFlag() {
  if (typeof document === 'undefined') return;
  delete document.documentElement.dataset.fsAppMounted;
}

function markStartupMounted() {
  if (typeof document === 'undefined') return;
  document.documentElement.dataset.fsAppMounted = '1';
  document.getElementById('fs-html-boot')?.remove();
}

function hasStartupMounted() {
  if (typeof document === 'undefined') return false;
  return document.documentElement.dataset.fsAppMounted === '1';
}

function renderStartupFallback(message, details = '') {
  if (typeof document === 'undefined') return;
  const rootElement = document.getElementById('root');
  if (!rootElement) return;

  const safeMessage = escapeHtml(message || 'FireSend failed to start.');
  const safeDetails = escapeHtml(details);

  rootElement.innerHTML = `
    <div style="min-height:100vh;display:flex;align-items:center;justify-content:center;padding:24px;background:#1a1a1a;color:#f1f1f1;font-family:'Segoe UI',system-ui,sans-serif;">
      <div style="width:min(720px,100%);border:1px solid rgba(173,190,230,0.22);border-radius:14px;background:rgba(255,255,255,0.02);padding:18px 18px 16px;box-shadow:0 16px 40px rgba(0,0,0,0.35);">
        <h1 style="margin:0;font-size:19px;line-height:1.3;">FireSend could not start</h1>
        <p style="margin:10px 0 0;font-size:13px;color:#d1d1d1;line-height:1.55;">${safeMessage}</p>
        ${safeDetails ? `<pre style="margin:10px 0 0;padding:10px 12px;border-radius:10px;background:rgba(0,0,0,0.28);border:1px solid rgba(255,149,163,0.35);color:#f1f1f1;font-size:12px;white-space:pre-wrap;word-break:break-word;max-height:36vh;overflow:auto;">${safeDetails}</pre>` : ''}
        <div style="margin-top:14px;display:flex;gap:8px;flex-wrap:wrap;">
          <button id="fs-startup-retry" style="border:1px solid #595959;background:#353535;color:#f1f1f1;border-radius:8px;padding:7px 14px;cursor:pointer;">Retry</button>
          <button id="fs-startup-reset" style="border:1px solid rgba(255,143,156,0.45);background:rgba(255,143,156,0.08);color:#f68989;border-radius:8px;padding:7px 14px;cursor:pointer;">Reset layout</button>
        </div>
      </div>
    </div>
  `;

  const retryButton = document.getElementById('fs-startup-retry');
  const resetButton = document.getElementById('fs-startup-reset');
  retryButton?.addEventListener('click', () => window.location.reload());
  resetButton?.addEventListener('click', () => {
    clearStoredLayout();
    window.location.reload();
  });
}

function StartupMountMarker({ onMounted }) {
  useEffect(() => {
    markStartupMounted();
    onMounted?.();
    return () => {
      clearStartupMountedFlag();
    };
  }, [onMounted]);
  return null;
}

function Shell() {
  const dialogs = useDialogs();
  const clientRef = useRef(null);
  if (!clientRef.current) {
    clientRef.current = createAppClient();
  }
  const client = clientRef.current;

  const [creds, setCreds] = useState(null);
  const [relayCreds, setRelayCreds] = useState(null);
  const [desktopUpdatePhase, setDesktopUpdatePhase] = useState('idle');
  const [themeMode, setThemeMode] = useState(() => getStoredActiveThemeId());
  const [showSetup, setShowSetup] = useState(() => isFreshInstall());
  // The server that is signed in to when the app starts. A space while that is still being found out: the form waits, or
  // the server the user picks by hand would be replaced.
  const [openingName, setOpeningName] = useState(() => (lastServer() ? ' ' : ''));
  const startupConnect = useRef(null);
  const themeWrite = useRef(null);
  const nextUpdateCheck = useRef(0);

  const activateTheme = useCallback((id, density) => setActiveTheme(id, {
    settings: {
      set(patch) {
        // Desktop settings writes merge against a cached full settings object.
        themeWrite.current = Promise.resolve(themeWrite.current).catch(() => {}).then(() => client.settings.set(patch));
        return themeWrite.current;
      },
    },
  }, density), [client]);

  useEffect(() => {
    if (themeMode !== SYSTEM_THEME_ID) return;
    return watchSystemTheme(() => applyThemeTokens(resolveTheme(SYSTEM_THEME_ID), getStoredDensity()));
  }, [themeMode]);

  useEffect(() => {
    let cancelled = false;

    const loadTheme = async () => {
      try {
        const settings = await client.settings.get();
        if (!cancelled && !themeWrite.current) {
          const targetTheme = resolveThemeId(settings.activeThemeId || settings.themeMode || getStoredActiveThemeId());
          const density = settings.uiDensity || getStoredDensity();
          setThemeMode(targetTheme);
          await activateTheme(targetTheme, density);
        }
      } catch {
        if (!cancelled && !themeWrite.current) {
          const fallback = getStoredActiveThemeId();
          setThemeMode(fallback);
          activateTheme(fallback);
        }
      }
    };

    loadTheme();

    return () => {
      cancelled = true;
    };
  }, [activateTheme, client]);

  useEffect(() => {
    let cancelled = false;

    const syncRelay = async () => {
      if (!creds?.sessionId) {
        if (!cancelled) setRelayCreds(null);
        return;
      }
      try {
        const active = await client.connection.activeSecondary();
        if (cancelled) return;
        if (active?.sessionId) {
          setRelayCreds({
            sessionId: active.sessionId,
            host: active.host,
            port: active.port,
            username: active.username,
            server: active.server,
            profileId: active.profileId,
            remotePath: active.realPath || active.remotePath || '.',
            hostFingerprint: active.hostFingerprint,
            allowRemoteExec: !!active.allowRemoteExec,
            desktop: true,
          });
        } else {
          setRelayCreds(null);
        }
      } catch {
        if (!cancelled) setRelayCreds(null);
      }
    };

    syncRelay();

    return () => {
      cancelled = true;
    };
  }, [client, creds?.profileId, creds?.sessionId]);


  useEffect(() => {
    applyPerformancePrefs(readPerformancePrefs());
    return listenPerformancePrefs((nextPrefs) => {
      applyPerformancePrefs(nextPrefs);
    });
  }, []);

  useEffect(() => {
    // At the start, and when somebody comes back to an app that has been open for hours. Without an answer: next time.
    const check = () => {
      if (Date.now() < nextUpdateCheck.current) return;
      nextUpdateCheck.current = Date.now() + 6 * 3600 * 1000;
      runDesktopUpdateCheck({ client, dialogs, silent: true, onPhaseChange: setDesktopUpdatePhase })
        .then((result) => { if (!result.ok) nextUpdateCheck.current = 0; }, () => {});
    };
    const start = window.setTimeout(() => {
      check();
      window.addEventListener('focus', check);
    }, 1200);
    return () => {
      window.clearTimeout(start);
      window.removeEventListener('focus', check);
    };
  }, [client, dialogs]);

  const changeThemeMode = async (nextThemeId) => {
    const target = resolveThemeId(nextThemeId);
    setThemeMode(target);
    await activateTheme(target);
  };

  // The server chosen last is the one that stays, whichever password or answer took longest.
  const turnRef = useRef(0);
  // For whoever connects elsewhere on the page: the answer says whether nothing was chosen since.
  const takeTurn = useCallback(() => {
    const turn = ++turnRef.current;
    return () => turn === turnRef.current;
  }, []);

  const handleDisconnect = async () => {
    turnRef.current += 1;
    try {
      await client.transfer.pauseAll();
    } catch {
      // Ignore pause failures.
    }
    try {
      await client.connection.close();
    } catch {
      // Ignore close failures while returning to the profile screen.
    }
    try {
      await client.connection.closeSecondary();
    } catch {
      // Ignore secondary close failures.
    }
    setCreds(null);
    setRelayCreds(null);
  };

  const handleRelayDisconnect = async () => {
    try {
      await client.connection.closeSecondary();
    } catch {
      // Ignore.
    }
    setRelayCreds(null);
  };

  // Resolve a saved profile by name (case-insensitive) then id.
  const resolveProfile = useCallback(async (profileRef) => {
    if (!profileRef) return null;
    const profiles = await client.presets.list();
    const key = String(profileRef).trim();
    const byName = profiles.find((p) => String(p?.name || '').toLowerCase() === key.toLowerCase());
    if (byName) return byName;
    const byId = profiles.find((p) => String(p?.id || '') === key);
    return byId || null;
  }, [client.presets]);

  const linkProblem = useCallback((message) => {
    dialogs.alert({ title: 'Could not open the link', message });
  }, [dialogs]);

  // Connect to a saved profile using its stored secret. Returns the creds
  // object (same shape ConnectScreen produces) or null on failure.
  const connectProfile = useCallback(async (profile, { failure = 'Could not open the link', turn = ++turnRef.current } = {}) => {
    if (!profile?.id) return null;
    let secret = {};
    try {
      secret = await client.presets.loadSecret(profile.id);
    } catch {
      // No stored secret — connection.open will surface the auth error.
    }
    if (turn !== turnRef.current) return null;
    try {
      const session = await client.connection.open({
        profile,
        secret: {
          password: secret?.password || undefined,
          privateKey: secret?.privateKey || undefined,
          passphrase: secret?.passphrase || undefined,
        },
      });
      const nextCreds = {
        sessionId: session.sessionId,
        protocol: profile.protocol,
        host: profile.host,
        port: profile.port,
        username: profile.username,
        proxyJump: profile.proxyJump || '',
        server: session.server,
        profileId: session.profileId,
        remotePath: session.realPath || profile.defaultRemotePath || profile.remotePath || '/',
        hostFingerprint: session.hostFingerprint,
        allowRemoteExec: !!profile.allowRemoteExec,
        desktop: true,
      };
      setCreds(nextCreds);
      return nextCreds;
    } catch (error) {
      if (error?.code === 'CONNECT_STOPPED') return null;
      let problem = error;
      try {
        const trusted = await askToTrustKey({ client, dialogs, error, host: profile.host });
        if (trusted && turn !== turnRef.current) return null;
        if (trusted) return connectAgainRef.current(profile, { failure, turn });
        if (trusted === false) return null;
      } catch (trustError) {
        problem = trustError;
      }
      dialogs.alert({
        title: failure,
        message: `Could not connect to ${profile.name || profile.host}: ${String(problem?.message || problem)}`,
      });
      return null;
    }
  }, [client, dialogs]);
  const connectAgainRef = useRef(connectProfile);
  useEffect(() => { connectAgainRef.current = connectProfile; });

  const connectSaved = useCallback(async (profile) => {
    setOpeningName(profile.name || profile.host);
    await connectProfile(profile, { failure: 'Could not connect' }).finally(() => setOpeningName(''));
  }, [connectProfile]);

  // Once: a session the page finds after a reload, or the last server when that is wished.
  useEffect(() => {
    const restoreSession = async () => {
      try {
        const active = await client.connection.active();
        if (active?.sessionId) {
          setCreds({
            sessionId: active.sessionId,
            protocol: active.protocol,
            host: active.host,
            port: active.port,
            username: active.username,
            server: active.server,
            profileId: active.profileId,
            remotePath: active.realPath || active.remotePath || '.',
            hostFingerprint: active.hostFingerprint,
            allowRemoteExec: !!active.allowRemoteExec,
            desktop: true,
          });
          return;
        }
      } catch {
        // No active desktop session to restore.
      }
      // Turn 0: whatever was chosen meanwhile comes first.
      await reconnectLast(client, (profile, options) => connectProfile(profile, { ...options, turn: 0 }), setOpeningName);
    };

    startupConnect.current ??= restoreSession().catch(() => {}).finally(() => setOpeningName(''));
  }, [client, connectProfile]);

  useEffect(() => {
    if (creds?.profileId) rememberServer(creds.profileId);
  }, [creds?.profileId]);

  useDeepLink(useCallback((link) => {
    if (link.action === 'focus') {
      // The deep-link plugin brings the window forward automatically; nothing
      // else to do. Kept as a no-op handler so the action is recognized.
      return;
    }

    // A link that leads nowhere must not stop a server that was chosen before it.
    const giveBack = (turn) => {
      if (turnRef.current === turn) turnRef.current = turn - 1;
    };

    if (link.action === 'endpoint') {
      // Raw sftp://user@host:port/path or ssh://... link clicked in a browser.
      // Parse it with the same parser the host field uses, then match a saved
      // profile by host+port+username so we can connect with its stored secret.
      // Endpoints carry no credentials, so a saved profile is required.
      (async () => {
        const parsed = parseConnectionTarget(link.endpoint);
        if (!parsed.isSupported || !parsed.host) {
          linkProblem('The link does not contain a server address FireSend can use.');
          return;
        }
        // Before the list is read: what is chosen meanwhile comes later than the link.
        const turn = ++turnRef.current;
        const profiles = await client.presets.list();
        const matched = profiles.find((p) => {
          const hostMatch = String(p?.host || '').toLowerCase() === parsed.host.toLowerCase();
          const portMatch = parsed.port ? Number(p?.port) === Number(parsed.port) : Number(p?.port) === 22;
          const userMatch = parsed.username
            ? String(p?.username || '').toLowerCase() === String(parsed.username).toLowerCase()
            : true;
          // An ssh or sftp link must not end in an unencrypted connection to the same address.
          return isSftp(p?.protocol) && hostMatch && portMatch && userMatch;
        });
        if (!matched) {
          giveBack(turn);
          linkProblem(`No saved server matches ${parsed.host}${parsed.port ? `:${parsed.port}` : ''}. Save it once in the sidebar with its password or key; after that the link connects.`);
          return;
        }
        await startupConnect.current;
        const connectedCreds = await connectProfile(matched, { turn });
        if (!connectedCreds) return;
        if (link.path) {
          openRemoteFile(client, connectedCreds, link.path).catch((error) => linkProblem(String(error?.message || error)));
        }
      })();
      return;
    }

    if (link.action === 'connect' || link.action === 'open') {
      if (!link.profile) {
        linkProblem('The link does not name a saved server.');
        return;
      }
      (async () => {
        const turn = ++turnRef.current;
        const profile = await resolveProfile(link.profile);
        if (!profile) {
          giveBack(turn);
          linkProblem(`No saved server is called "${link.profile.slice(0, 80)}".`);
          return;
        }
        await startupConnect.current;
        const connectedCreds = await connectProfile(profile, { turn });
        if (!connectedCreds) return;
        // For `open`, route the remote file through App's editor-window path.
        if (link.action === 'open' && link.path) {
          openRemoteFile(client, connectedCreds, link.path).catch((error) => linkProblem(String(error?.message || error)));
        }
      })();
    }
  }, [client, connectProfile, linkProblem, resolveProfile]));

  return (
    <>
      {desktopUpdatePhase !== 'idle' && (
        <div
          style={{
            position: 'fixed',
            right: 16,
            bottom: 16,
            zIndex: 22000,
            background: 'var(--fs-topbar)',
            border: '1px solid var(--fs-accent-border)',
            borderRadius: 10,
            padding: '10px 12px',
            color: 'var(--fs-text)',
            fontSize: 11,
            boxShadow: '0 14px 32px rgba(0,0,0,0.35)',
          }}
        >
          {desktopUpdatePhase}
        </div>
      )}
      <App
        creds={creds}
        onConnect={setCreds}
        onConnectSaved={connectSaved}
        takeTurn={takeTurn}
        onDisconnect={handleDisconnect}
        openingName={openingName}
        relayCreds={relayCreds}
        onRelayConnect={setRelayCreds}
        onRelayDisconnect={handleRelayDisconnect}
        themeMode={themeMode}
        onThemeModeChange={changeThemeMode}
      />
      {showSetup && (
        <FirstRunSetup client={client} onThemeChange={changeThemeMode} onDone={() => setShowSetup(false)} />
      )}
    </>
  );
}

clearStartupMountedFlag();

let startupWatchdogId = 0;
if (typeof window !== 'undefined') {
  startupWatchdogId = window.setTimeout(() => {
    if (hasStartupMounted()) return;
    renderStartupFallback(
      'The app did not finish booting in time.',
      'This is usually caused by stale cached assets or a startup exception. Use Reset layout to recover quickly.',
    );
  }, STARTUP_WATCHDOG_MS);

  window.addEventListener('error', (event) => {
    if (hasStartupMounted()) return;
    renderStartupFallback(
      event?.message || 'Unexpected startup error.',
      String(event?.error?.stack || event?.error?.message || ''),
    );
  });
  window.addEventListener('unhandledrejection', (event) => {
    if (hasStartupMounted()) return;
    const reason = event?.reason;
    renderStartupFallback(
      'A startup promise failed before the app mounted.',
      String(reason?.stack || reason?.message || reason || ''),
    );
  });
}

try {
  const rootElement = document.getElementById('root');
  if (!rootElement) {
    throw new Error('Missing #root mount element.');
  }
  createRoot(rootElement).render(
    <AppRecoveryBoundary
      onError={(error) => {
        console.error('Startup render failure:', error);
      }}
    >
      <QueryClientProvider client={queryClient}>
        <DialogProvider>
          <StartupMountMarker
            onMounted={() => {
              if (startupWatchdogId) {
                window.clearTimeout(startupWatchdogId);
                startupWatchdogId = 0;
              }
            }}
          />
          <Shell />
        </DialogProvider>
      </QueryClientProvider>
    </AppRecoveryBoundary>,
  );
} catch (error) {
  renderStartupFallback(
    'FireSend failed to render the startup shell.',
    String(error?.stack || error?.message || error || ''),
  );
}
