import assert from 'node:assert/strict';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { installBridge } from './bridge.mjs';
import { serve } from './server.mjs';

test('synthetic catalog, event lifecycle and comparison agree', async t => {
  globalThis.window = {};
  t.after(() => { delete globalThis.window; });
  const now = Date.UTC(2026, 3, 21, 13, 30);
  installBridge({ indexed: false, now });
  const { invoke, transformCallback } = window.__TAURI_INTERNALS__;
  const { drives: [{ volume }], scans } = await invoke('locations');
  assert.deepEqual(scans, []);
  const events = [];
  const event = 'scan-updated';
  const handler = transformCallback(e => events.push(e));
  const eventId = await invoke('plugin:event|listen', { event, handler });
  const summary = await invoke('scan', { volume });
  window.__TAURI_EVENT_PLUGIN_INTERNALS__.unregisterListener(event, eventId);
  await invoke('plugin:event|unlisten', { event, eventId });
  await invoke('scan', { volume });
  assert.deepEqual(events, [{ event, id: eventId, payload: summary }]);
  assert.deepEqual((await invoke('locations')).scans, [summary]);
  installBridge({ indexed: true, now });
  assert.deepEqual((await window.__TAURI_INTERNALS__.invoke('locations')).scans, [summary]);

  const root = await invoke('get', { volume, id: '5' });
  const tree = await invoke('tree', { volume, parent: root.id });
  const ids = new Set([root.id]);
  for (const item of tree) {
    assert.ok(ids.has(item.parentId));
    assert.ok(!ids.has(item.id));
    ids.add(item.id);
  }
  const search = query => invoke('search', { volume, query });
  const children = await search({ parent: root.id });
  assert.equal(children[0].name, 'Studio Projects');
  assert.equal(children.reduce((size, item) => size + item.bytes, 0), summary.bytes);
  assert.equal(tree.filter(item => !item.isDirectory).length, summary.files);
  assert.deepEqual(await search({ parent: root.id, offset: 1, limit: 2 }), children.slice(1, 3));
  const [coast] = await search({ foldersOnly: true, query: 'COAST' });
  const [crumbs, map] = await invoke('folder_view', { volume, id: coast.id });
  assert.deepEqual(crumbs.map(item => item.name), [volume, 'Studio Projects', 'North Coast']);
  assert.deepEqual(map, await invoke('tree', { volume, parent: coast.id }));
  assert.equal(coast.path, 'O:\\Studio Projects\\North Coast');
  const comparison = await invoke('growth', { volume, days: 7 });
  assert.equal(comparison.currentDay - comparison.baselineDay, 7);
  assert.equal(comparison.changes[0].current, coast.bytes);
  for (const { previous, current, delta } of comparison.changes) assert.equal(current - previous, delta);
});

test('MCP setup reports executable availability and the optional index override', async t => {
  globalThis.window = {};
  t.after(() => { delete globalThis.window; });
  const now = Date.UTC(2026, 3, 21, 13, 30);
  const executable = 'C:\\Orbit Tools\\orbit-mcp.exe';
  const indexDir = 'O:\\Custom index\\Orbit';
  for (const options of [{}, { indexDir }, { mcpAvailable: false }]) {
    installBridge({ indexed: false, now, ...options });
    const { invoke } = window.__TAURI_INTERNALS__;
    assert.deepEqual(await invoke('mcp_setup'), {
      executable, available: options.mcpAvailable ?? true, indexDir: options.indexDir ?? null,
    });
    assert.deepEqual((await invoke('locations')).scans, []);
  }
});

test('a synthetic Fast failure preserves the Standard index and publishes no scan events', async t => {
  globalThis.window = {};
  t.after(() => { delete globalThis.window; });
  const scanError = 'Unreadable journal';
  installBridge({ indexed: true, now: Date.UTC(2026, 3, 21, 13, 30), journal: false, scanError });
  const { invoke, transformCallback } = window.__TAURI_INTERNALS__;
  const { scans } = await invoke('locations');
  assert.equal(scans[0].journal, false);
  const events = [];
  for (const event of ['scan-progress', 'scan-updated']) {
    await invoke('plugin:event|listen', { event, handler: transformCallback(e => events.push(e.event)) });
  }
  await assert.rejects(invoke('scan', { volume: 'O:', fast: true }), { message: scanError });
  assert.deepEqual(events, []);
  assert.deepEqual((await invoke('locations')).scans, scans);
  assert.deepEqual(await invoke('scan', { volume: 'O:', fast: false }), scans[0]);
  assert.deepEqual(events, ['scan-progress', 'scan-updated']);
});

test('loopback server serves Vite assets and excludes files outside dist', async t => {
  const temp = join(tmpdir(), 'opencode');
  await mkdir(temp, { recursive: true });
  const base = await mkdtemp(join(temp, 'orbit-server-test-'));
  t.after(() => rm(base, { recursive: true, force: true }));
  const dist = join(base, 'dist');
  await mkdir(join(dist, 'assets'), { recursive: true });
  await writeFile(join(base, 'private.txt'), 'outside');
  await writeFile(join(dist, 'index.html'), '<div id="root"></div>');
  await writeFile(join(dist, 'assets', 'app.js'), 'export default 42;');
  const server = await serve(dist);
  try {
    assert.match(server.origin, /^http:\/\/127\.0\.0\.1:\d+$/);
    const html = await fetch(server.origin);
    assert.equal(await html.text(), '<div id="root"></div>');
    const js = await fetch(`${server.origin}/assets/app.js?v=1`);
    assert.match(js.headers.get('content-type'), /javascript/);
    assert.equal(await js.text(), 'export default 42;');
    assert.equal((await fetch(`${server.origin}/..%2Fprivate.txt`)).status, 404);
    assert.equal((await fetch(`${server.origin}/private.txt`)).status, 404);
  } finally {
    await server.close();
  }
});
