import { create } from 'zustand';
import { immer } from 'zustand/middleware/immer';

const initialState = {
  /** Whether an active SSH session exists */
  isConnected: false,
  /** Full profile object from the DB (mapProfileRecord shape) */
  activeProfile: null,
  /** Tauri session ID string */
  sessionId: null,
  /** Relay/secondary connection creds */
  relayCreds: null,
  /** Whether a connection attempt is currently in progress */
  isConnecting: false,
  /** Last connection error message (string | null) */
  connectionError: null,
};

export const useConnectionStore = create(
  immer((set) => ({
    ...initialState,

    /**
     * Called after `client.connection.open()` succeeds.
     * creds shape: { sessionId, host, port, username, profileId, remotePath, hostFingerprint, allowRemoteExec }
     */
    onConnected(creds, profile = null) {
      set((state) => {
        state.isConnected = true;
        state.isConnecting = false;
        state.connectionError = null;
        state.sessionId = creds.sessionId || null;
        // PERF: Store the full profile so FileBrowser can derive profileId without
        // a separate Tauri call: connectionStore.getState().activeProfile?.id
        state.activeProfile = profile || {
          id: creds.profileId || null,
          host: creds.host,
          port: creds.port,
          username: creds.username,
          remotePath: creds.remotePath,
          allowRemoteExec: creds.allowRemoteExec,
        };
      });
    },

    /**
     * Called after relay (secondary) connection opens.
     */
    onRelayConnected(relayCreds) {
      set((state) => {
        state.relayCreds = relayCreds;
      });
    },

    onRelayDisconnected() {
      set((state) => {
        state.relayCreds = null;
      });
    },

    /** Mark a connection attempt as in-progress. */
    setConnecting(isConnecting) {
      set((state) => {
        state.isConnecting = isConnecting;
        if (isConnecting) state.connectionError = null;
      });
    },

    /** Record a connection error. */
    setError(error) {
      set((state) => {
        state.connectionError = typeof error === 'string' ? error : (error?.message || String(error));
        state.isConnecting = false;
      });
    },

    /** Called on disconnect — resets all connection state. */
    disconnect() {
      set(() => ({ ...initialState }));
    },
  })),
);
