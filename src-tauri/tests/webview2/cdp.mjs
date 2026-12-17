// Minimal Chrome DevTools Protocol client for the Arc Power WebView2 mock host.
// Node 22+ built-ins only: the global WebSocket (undici) and fetch.
//
// The driver deliberately implements a small surface:
//   Runtime.enable / Runtime.evaluate     (DOM assertions + in-page actions)
//   Runtime.consoleAPICalled             (console log capture)
//   Runtime.exceptionThrown              (uncaught renderer errors)
//   Page.enable / Page.reload
//   Page.captureScreenshot               (key-assertion evidence)
//   Emulation.setDeviceMetricsOverride  (1280x820 evidence size)

const DEFAULT_TIMEOUT_MS = 15000;

export class CdpError extends Error {}

export class CdpClient {
  #socket;
  #nextId = 1;
  #pending = new Map();
  #listeners = new Map();
  #closed = false;

  static async connect(wsUrl, { timeoutMs = DEFAULT_TIMEOUT_MS } = {}) {
    if (typeof WebSocket !== 'function') {
      throw new CdpError('This Node runtime has no global WebSocket (Node 22+ is required)');
    }
    const socket = new WebSocket(wsUrl);
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        socket.close();
        reject(new CdpError(`CDP WebSocket did not open within ${timeoutMs} ms: ${wsUrl}`));
      }, timeoutMs);
      socket.addEventListener('open', () => { clearTimeout(timer); resolve(); }, { once: true });
      socket.addEventListener('error', (event) => {
        clearTimeout(timer);
        reject(new CdpError(`CDP WebSocket failed to open: ${wsUrl} (${event?.message ?? 'error'})`));
      }, { once: true });
    });
    return new CdpClient(socket);
  }

  constructor(socket) {
    this.#socket = socket;
    socket.addEventListener('message', (event) => this.#onMessage(event.data));
    socket.addEventListener('close', () => {
      this.#closed = true;
      for (const pending of this.#pending.values()) {
        clearTimeout(pending.timer);
        pending.reject(new CdpError(`CDP connection closed while waiting for ${pending.method}`));
      }
      this.#pending.clear();
    });
  }

  #onMessage(data) {
    let message;
    try {
      message = JSON.parse(typeof data === 'string' ? data : Buffer.from(data).toString('utf8'));
    } catch { return; }
    if (message.id !== undefined) {
      const pending = this.#pending.get(message.id);
      if (!pending) return;
      this.#pending.delete(message.id);
      clearTimeout(pending.timer);
      if (message.error) pending.reject(new CdpError(`${pending.method}: ${message.error.message} (${message.error.code})`));
      else pending.resolve(message.result ?? {});
      return;
    }
    if (!message.method) return;
    for (const listener of this.#listeners.get(message.method) ?? []) {
      try { listener(message.params ?? {}); } catch { /* a listener must never break the client */ }
    }
  }

  send(method, params = {}, timeoutMs = DEFAULT_TIMEOUT_MS) {
    if (this.#closed) return Promise.reject(new CdpError(`CDP connection is closed (${method})`));
    const id = this.#nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.#pending.delete(id);
        reject(new CdpError(`CDP ${method} timed out after ${timeoutMs} ms`));
      }, timeoutMs);
      this.#pending.set(id, { resolve, reject, timer, method });
      try {
        this.#socket.send(JSON.stringify({ id, method, params }));
      } catch (error) {
        this.#pending.delete(id);
        clearTimeout(timer);
        reject(new CdpError(`CDP ${method} send failed: ${error.message}`));
      }
    });
  }

  on(method, listener) {
    const listeners = this.#listeners.get(method) ?? [];
    listeners.push(listener);
    this.#listeners.set(method, listeners);
    return () => {
      const current = this.#listeners.get(method) ?? [];
      this.#listeners.set(method, current.filter((entry) => entry !== listener));
    };
  }

  async evaluate(expression, { awaitPromise = true, timeoutMs } = {}) {
    const result = await this.send('Runtime.evaluate', {
      expression,
      awaitPromise,
      returnByValue: true,
      userGesture: true,
    }, timeoutMs);
    if (result.exceptionDetails) {
      const details = result.exceptionDetails;
      const description = details.exception?.description ?? details.text ?? 'evaluation failed';
      throw new CdpError(`In-page exception: ${description}`);
    }
    return result.result?.value;
  }

  async waitFor(expression, { timeoutMs = 10000, intervalMs = 100, description = expression } = {}) {
    const deadline = Date.now() + timeoutMs;
    let lastValue;
    for (;;) {
      try {
        lastValue = await this.evaluate(expression, { timeoutMs: Math.max(1000, Math.min(5000, timeoutMs)) });
      } catch (error) {
        lastValue = `<error: ${error.message}>`;
      }
      if (lastValue) return lastValue;
      if (Date.now() >= deadline) {
        throw new CdpError(`Timed out after ${timeoutMs} ms waiting for: ${description} (last value: ${JSON.stringify(lastValue)})`);
      }
      await new Promise((resolve) => setTimeout(resolve, intervalMs));
    }
  }

  reload({ ignoreCache = false } = {}) {
    return this.send('Page.reload', { ignoreCache });
  }

  async screenshot({ width = 1280, height = 820 } = {}) {
    let overridden = false;
    try {
      await this.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
      overridden = true;
    } catch { /* the viewport override is best effort; the capture below is the real evidence */ }
    try {
      if (overridden) {
        await this.evaluate('new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))))');
      }
      const { data } = await this.send('Page.captureScreenshot', { format: 'png', fromSurface: true, captureBeyondViewport: false });
      return Buffer.from(data, 'base64');
    } finally {
      if (overridden) await this.send('Emulation.clearDeviceMetricsOverride').catch(() => {});
    }
  }

  close() {
    this.#closed = true;
    try { this.#socket.close(); } catch { /* already closed */ }
  }
}
