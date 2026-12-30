import { create } from 'zustand';
import { listen } from '@tauri-apps/api/event';

function normalizeSample(payload = {}) {
  const timestamp = Number(payload.timestamp ?? Date.now());
  return {
    timestamp,
    label: new Date(timestamp).toLocaleTimeString(),
    uploadSpeed: Number(payload.uploadSpeed ?? 0),
    downloadSpeed: Number(payload.downloadSpeed ?? 0),
    relaySpeed: Number(payload.relaySpeed ?? 0),
    activeTransfers: Number(payload.activeTransfers ?? 0),
    queuedTransfers: Number(payload.queuedTransfers ?? 0),
    failedTransfers: Number(payload.failedTransfers ?? 0),
    activeDeleteJobs: Number(payload.activeDeleteJobs ?? 0),
    cpuPercent: payload.cpuPercent ?? null,
    usedMemoryBytes: payload.usedMemoryBytes ?? null,
    totalMemoryBytes: payload.totalMemoryBytes ?? null,
    servers: payload.servers ?? {},
  };
}

const peaksKey = 'firesend.speedPeaks.v1';

function loadPeaks() {
  try {
    const stored = JSON.parse(localStorage.getItem(peaksKey));
    if (!stored || typeof stored !== 'object' || Array.isArray(stored)) return {};
    return Object.fromEntries(Object.entries(stored).filter(([, peak]) =>
      Number.isFinite(peak?.upload) && peak.upload >= 0 &&
      Number.isFinite(peak?.download) && peak.download >= 0
    ).slice(-200));
  } catch {
    return {};
  }
}

let lastWrite = -Infinity;
let pending = false;
let isListening = false;
let unlistenFn = null;

export const useStatsStore = create((set, get) => ({
  samples: [],
  latestSample: null,
  peakUpload: 0,
  peakDownload: 0,
  peaks: loadPeaks(),
  serverId: null,
  setServer: (serverId) => set({ serverId }),

  addSample: (rawPayload) => {
    const sample = normalizeSample(rawPayload);
    set((state) => {
      const prev = state.latestSample;
      const isIdleNow = sample.uploadSpeed === 0 && sample.downloadSpeed === 0 && sample.activeTransfers === 0 && sample.queuedTransfers === 0 && sample.activeDeleteJobs === 0;
      const wasIdleBefore = prev && prev.uploadSpeed === 0 && prev.downloadSpeed === 0 && prev.activeTransfers === 0 && prev.queuedTransfers === 0 && prev.activeDeleteJobs === 0;

      const cutoff = sample.timestamp - 60_000;
      let next;
      if (isIdleNow && wasIdleBefore && state.samples.length > 0) {
        const lastInArray = state.samples[state.samples.length - 1];
        if (lastInArray.uploadSpeed === 0 && lastInArray.downloadSpeed === 0) {
          next = [...state.samples.slice(0, -1), sample];
        } else {
          next = [...state.samples.filter((item) => item.timestamp >= cutoff), sample];
        }
      } else {
        next = state.samples.filter(
          (item) => item.timestamp >= cutoff && item.timestamp !== sample.timestamp
        );
        next.push(sample);
      }
      const windowed = next.slice(-60);

      const peakUpload = Math.max(state.peakUpload, sample.uploadSpeed);
      const peakDownload = Math.max(state.peakDownload, sample.downloadSpeed);

      let peaks = state.peaks;
      for (const [serverId, [uploadSpeed, downloadSpeed]] of Object.entries(sample.servers)) {
        const { upload = 0, download = 0 } = peaks[serverId] ?? {};
        if (uploadSpeed > upload || downloadSpeed > download) {
          peaks = { ...peaks, [serverId]: { upload: Math.max(upload, uploadSpeed), download: Math.max(download, downloadSpeed) } };
          const ids = Object.keys(peaks);
          if (ids.length > 200) delete peaks[ids[0]];
          pending = true;
        }
      }
      const now = Date.now();
      if (pending && (now - lastWrite >= 1000 || (!sample.uploadSpeed && !sample.downloadSpeed))) {
        lastWrite = now;
        pending = false;
        try {
          localStorage.setItem(peaksKey, JSON.stringify(peaks));
        } catch {
          // Keep tracking in memory when storage is unavailable.
        }
      }

      return {
        peaks,
        samples: windowed,
        latestSample: sample,
        peakUpload,
        peakDownload,
      };
    });
  },

  startListening: async () => {
    if (isListening) return;
    isListening = true;

    try {
      unlistenFn = await listen('stats:sample', (event) => {
        get().addSample(event?.payload);
      });
    } catch (err) {
      console.warn('Failed to attach global stats:sample listener:', err);
      isListening = false;
    }
  },

  stopListening: () => {
    if (unlistenFn) {
      unlistenFn();
      unlistenFn = null;
    }
    isListening = false;
  },
}));
