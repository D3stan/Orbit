import { once } from 'node:events';
import { readFile, readdir } from 'node:fs/promises';
import { createServer } from 'node:http';
import { extname, join } from 'node:path';

const types = {
  '.html': 'text/html; charset=utf-8', '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8', '.json': 'application/json', '.svg': 'image/svg+xml',
  '.woff2': 'font/woff2', '.woff': 'font/woff', '.png': 'image/png', '.ico': 'image/x-icon',
  '.webp': 'image/webp', '.jpg': 'image/jpeg', '.wasm': 'application/wasm',
};

export async function serve(dist) {
  // Only serve regular files discovered under dist. Never resolve a request as a disk path.
  const files = new Map();
  async function collect(dir, prefix) {
    for (const entry of await readdir(dir, { withFileTypes: true })) {
      const path = join(dir, entry.name);
      const url = prefix + encodeURIComponent(entry.name);
      if (entry.isDirectory()) await collect(path, `${url}/`);
      if (entry.isFile()) files.set(url, path);
    }
  }
  await collect(dist, '/');
  if (!files.has('/index.html')) throw new Error(`Build the desktop first: missing ${dist}/index.html`);
  files.set('/', files.get('/index.html'));
  const server = createServer(async (req, res) => {
    const url = req.url.split('?')[0];
    const path = files.get(url);
    if (!path) return res.writeHead(url === '/favicon.ico' ? 204 : 404).end();
    try {
      const body = await readFile(path);
      res.writeHead(200, { 'Content-Type': types[extname(path)] ?? 'application/octet-stream' }).end(body);
    } catch {
      res.writeHead(500).end();
    }
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return {
    origin: `http://127.0.0.1:${server.address().port}`,
    close: () => new Promise(resolve => {
      server.close(resolve);
      server.closeAllConnections();
    }),
  };
}
