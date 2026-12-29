// Minimal Electron shim for the isolated preview bundle. Mirrors the exact
// contextBridge/ipcRenderer surface that src/preload.cjs uses, backed by the
// in-page preview fixture backend. No native host, IPC socket, or WebView2.

import { previewBridge } from './preview-fixtures.mjs';

export const contextBridge = {
  exposeInMainWorld(name, value) {
    if (name !== 'arcPower' && name !== 'arcPowerSplash') {
      throw new Error(`Unexpected preload global: ${String(name)}`);
    }
    Object.defineProperty(window, name, {
      configurable: false,
      enumerable: true,
      writable: false,
      value: Object.freeze(value),
    });
  },
};

export const ipcRenderer = {
  invoke(channel, ...args) {
    return previewBridge.invoke(channel, ...args);
  },
  on(channel, listener) {
    previewBridge.on(channel, listener);
  },
  removeListener(channel, listener) {
    previewBridge.removeListener(channel, listener);
  },
};
