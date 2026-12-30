// Vitest setup and mock IPC infrastructure for Tauri frontend unit tests

import { vi, beforeEach } from 'vitest';

// Setup Tauri invoke mocks
const mockInvoke = vi.fn();

if (typeof globalThis.window === 'undefined') {
  globalThis.window = globalThis;
}

globalThis.window.__TAURI_INTERNALS__ = {
  invoke: mockInvoke,
};
globalThis.window.__TAURI__ = {
  core: {
    invoke: mockInvoke,
  },
};

// Setup localStorage mock
class LocalStorageMock {
  constructor() {
    this.store = {};
  }
  clear() {
    this.store = {};
  }
  getItem(key) {
    return this.store[key] || null;
  }
  setItem(key, value) {
    this.store[key] = String(value);
  }
  removeItem(key) {
    delete this.store[key];
  }
}

const mockStorage = new LocalStorageMock();
globalThis.localStorage = mockStorage;
globalThis.window.localStorage = mockStorage;

// Setup mock document
if (typeof globalThis.document === 'undefined') {
  const styles = {};
  const dataset = {};
  globalThis.document = {
    documentElement: {
      dataset,
      style: {
        cssText: '',
        setProperty: (k, v) => { styles[k] = v; },
        getPropertyValue: (k) => styles[k] || '',
        removeProperty: (k) => { delete styles[k]; },
      },
    },
  };
}

beforeEach(() => {
  mockInvoke.mockReset();
  mockStorage.clear();
  globalThis.window.__TAURI_INTERNALS__ = {
    invoke: mockInvoke,
  };
  globalThis.window.__TAURI__ = {
    core: {
      invoke: mockInvoke,
    },
  };
});

export { mockInvoke };
