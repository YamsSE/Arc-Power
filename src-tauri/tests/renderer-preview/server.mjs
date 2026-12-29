// Loopback static server for the staged preview. Binds only 127.0.0.1:0,
// serves only files inside the staged preview directory, and never proxies or
// reaches the network.

import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';

const CONTENT_TYPES = new Map([
  ['.html', 'text/html; charset=utf-8'],
  ['.js', 'text/javascript; charset=utf-8'],
  ['.mjs', 'text/javascript; charset=utf-8'],
  ['.css', 'text/css; charset=utf-8'],
  ['.json', 'application/json; charset=utf-8'],
  ['.png', 'image/png'],
  ['.webp', 'image/webp'],
  ['.svg', 'image/svg+xml'],
  ['.ico', 'image/x-icon'],
  ['.woff2', 'font/woff2'],
  ['.md', 'text/plain; charset=utf-8'],
]);

export async function startPreviewServer(stageDir) {
  const root = path.resolve(stageDir);
  const rootPrefix = root.endsWith(path.sep) ? root : root + path.sep;
  const requests = [];
  const server = http.createServer((req, res) => {
    const method = req.method ?? 'GET';
    let status = 200;
    let targetPath = null;
    const finish = () => {
      if (requests.length < 500) requests.push({ method, url: req.url ?? '/', path: targetPath ? path.relative(root, targetPath).replace(/\\/g, '/') : null, status });
    };
    if (method !== 'GET' && method !== 'HEAD') {
      status = 405;
      res.writeHead(405, { 'Content-Type': 'text/plain; charset=utf-8', Allow: 'GET, HEAD' });
      res.end('Method Not Allowed');
      finish();
      return;
    }
    try {
      const url = new URL(req.url ?? '/', 'http://127.0.0.1');
      const decoded = decodeURIComponent(url.pathname);
      if (decoded.includes('\0') || decoded.includes('\\')) throw new Error('invalid path');
      const relative = decoded.replace(/^\/+/, '');
      let resolved = path.resolve(root, relative);
      if (resolved !== root && !resolved.startsWith(rootPrefix)) {
        status = 403;
        res.writeHead(403, { 'Content-Type': 'text/plain; charset=utf-8' });
        res.end('Forbidden');
        finish();
        return;
      }
      if (resolved === root) resolved = path.join(root, 'renderer', 'index.html');
      let stat = fs.statSync(resolved);
      if (stat.isDirectory()) {
        resolved = path.join(resolved, 'index.html');
        stat = fs.statSync(resolved);
      }
      if (!stat.isFile()) throw new Error('not a file');
      targetPath = resolved;
      const body = fs.readFileSync(resolved);
      const type = CONTENT_TYPES.get(path.extname(resolved).toLowerCase()) ?? 'application/octet-stream';
      res.writeHead(200, {
        'Content-Type': type,
        'Content-Length': body.length,
        'Cache-Control': 'no-store',
        'X-Content-Type-Options': 'nosniff',
      });
      if (method === 'HEAD') res.end();
      else res.end(body);
      finish();
    } catch {
      status = 404;
      res.writeHead(404, { 'Content-Type': 'text/plain; charset=utf-8' });
      res.end('Not Found');
      finish();
    }
  });

  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      server.off('error', reject);
      resolve();
    });
  });
  const address = server.address();
  const port = typeof address === 'object' && address ? address.port : null;
  if (!Number.isInteger(port) || port <= 0) throw new Error('Preview server did not publish an ephemeral port');

  return {
    host: '127.0.0.1',
    port,
    baseUrl: `http://127.0.0.1:${port}`,
    requests,
    close: () => new Promise((resolve) => {
      server.close(() => resolve());
      server.closeAllConnections?.();
    }),
  };
}
