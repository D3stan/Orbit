import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { copyFile, mkdir, mkdtemp, readFile, rm } from 'node:fs/promises';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';
import { chromium } from 'playwright-core';
import { installBridge } from './bridge.mjs';
import { serve } from './server.mjs';

const dist = resolve(import.meta.dirname, '../../desktop/dist');
const output = resolve(process.argv[2] ?? join(import.meta.dirname, 'screenshots'));
const large = { width: 1420, height: 900 };
const compact = { width: 940, height: 620 };
const now = Date.parse('2026-04-21T13:30:00Z');

function findBrowser() {
  const dirs = [process.env.ProgramFiles, process.env['ProgramFiles(x86)'], process.env.LOCALAPPDATA];
  for (const exe of ['Microsoft/Edge/Application/msedge.exe', 'Google/Chrome/Application/chrome.exe']) {
    for (const dir of dirs) {
      if (dir && existsSync(join(dir, exe))) return join(dir, exe);
    }
  }
  throw new Error('Install Microsoft Edge or Google Chrome in a standard Windows location.');
}

async function capture(page, name) {
  await page.evaluate(async () => {
    await document.fonts.ready;
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  });
  const path = join(output, `${name}.png`);
  await page.screenshot({ path, animations: 'disabled', caret: 'hide' });
  console.log(path);
}

async function exercise(context, origin, indexed) {
  const page = await context.newPage();
  await page.clock.setFixedTime(now);
  await page.addInitScript(installBridge, { indexed, now });
  await page.goto(origin);
  const driveName = /Studio SSD|\bO:/i;
  const drive = page.getByText(driveName).filter({ visible: true }).first();
  if (!indexed) {
    await drive.waitFor();
    await capture(page, 'overview-large');
    await page.setViewportSize(compact);
    await drive.waitFor();
    await capture(page, 'overview-compact');
    await page.close();
    return;
  }

  const folder = page.getByText('Studio Projects').filter({ visible: true }).first();
  const button = name => page.getByRole('button', { name }).filter({ visible: true }).first();
  // Some shells restore the last index immediately; others start on the drive picker.
  await folder.or(drive).first().waitFor();
  if (!await folder.isVisible()) {
    const open = button(/^(?:open|browse|explore|view)(?:$| .*\b(?:scan|index|results|drive|volume)\b| .*O:)/i);
    const volume = button(driveName);
    if (await open.isVisible()) {
      await open.click();
    } else {
      await (await volume.isVisible() ? volume : drive).click();
      if (!await folder.isVisible() && await open.isVisible()) await open.click();
    }
  }
  await folder.waitFor();
  await page.getByText('Backups').filter({ visible: true }).first().waitFor();
  await capture(page, 'populated-large');
  await page.setViewportSize(compact);
  await folder.waitFor();
  await capture(page, 'populated-compact');
  await page.setViewportSize(large);

  const treemap = button(/tree\s*map/i);
  if (await treemap.isVisible()) {
    await treemap.click();
    await capture(page, 'treemap');
  } else console.log('Skipped treemap: no visible Treemap button.');
  const compare = button(/\b(compare|comparison|growth|changes)\b/i);
  if (await compare.isVisible()) {
    await compare.click();
    await page.getByText('North Coast').filter({ visible: true }).first().waitFor();
    await capture(page, 'compare');
  } else console.log('Skipped comparison: no visible Compare button.');
}

async function run() {
  assert.equal(process.platform, 'win32', 'This preview requires Windows.');
  const executablePath = findBrowser();
  const seed = join(homedir(), '.config', 'opencode', 'chrome-seed', 'Local State');
  const temp = join(process.env.LOCALAPPDATA, 'Temp', 'opencode');
  await mkdir(temp, { recursive: true });
  await mkdir(output, { recursive: true });
  const server = await serve(dist);
  let profile, context;
  const errors = [];
  try {
    profile = await mkdtemp(join(temp, 'orbit-preview-'));
    // A fresh, unseeded Chromium profile can trigger Windows sign-in failures.
    // Copy and validate before the only launch. Never fall back to an empty profile.
    const state = join(profile, 'Local State');
    await copyFile(seed, state);
    const valid = await readFile(state, 'utf8').then(text => {
      try {
        const data = JSON.parse(text);
        return data && typeof data === 'object' && !Array.isArray(data) && Object.keys(data).length > 0;
      } catch { return false; }
    });
    assert.ok(valid, 'Missing or invalid Local State seed; refusing to start a browser.');
    context = await chromium.launchPersistentContext(profile, {
      executablePath, headless: true, viewport: large, deviceScaleFactor: 1,
      locale: 'en-US', timezoneId: 'UTC', colorScheme: 'dark', reducedMotion: 'reduce', serviceWorkers: 'block',
    });
    context.setDefaultTimeout(10000);
    context.on('weberror', event => errors.push(event.error().stack ?? String(event.error())));
    context.on('console', msg => { if (msg.type() === 'error') errors.push(msg.text()); });
    context.on('response', response => {
      if (response.status() >= 400) errors.push(`${response.status()} ${response.url()}`);
    });
    await context.route('**/*', route => {
      if (new URL(route.request().url()).origin === server.origin) return route.continue();
      errors.push(`Blocked non-preview request: ${route.request().url()}`);
      return route.abort();
    });
    await exercise(context, server.origin, false);
    await exercise(context, server.origin, true);
  } finally {
    try {
      await context?.close();
    } finally {
      await server.close();
      if (profile) await rm(profile, { recursive: true, force: true, maxRetries: 5 });
      if (errors.length) console.error(errors.join('\n'));
    }
  }
  assert.equal(errors.length, 0, 'Browser errors during preview');
  console.log('Orbit desktop smoke test passed.');
}

await run();
