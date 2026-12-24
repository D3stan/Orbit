import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { copyFile, mkdir, mkdtemp, readFile, rm } from 'node:fs/promises';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';
import { chromium } from 'playwright-core';
import { installBridge } from './bridge.mjs';
import { checkInteractions } from './interactions.mjs';
import { serve } from './server.mjs';
import { checkSettings } from './settings.mjs';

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
    const options = page.getByRole('complementary', { name: 'Scan options' });
    assert.equal(await options.getByRole('button').first().innerText(), 'Standard scan');
    await options.getByRole('button', { name: /Fast NTFS scan/ }).click();
    const confirmation = page.getByRole('dialog');
    await confirmation.getByText(/unsigned preview/).waitFor();
    await confirmation.getByText(/MCP access requires/).waitFor();
    await confirmation.getByRole('button', { name: 'Cancel' }).click();
    await confirmation.waitFor({ state: 'hidden' });
    await page.setViewportSize(compact);
    await drive.waitFor();
    const capacity = page.getByRole('navigation', { name: 'Drives and folders' }).getByText(/GiB free of/);
    assert.ok(await capacity.evaluate(element => element.scrollWidth <= element.clientWidth), 'Sidebar capacity truncated');
    await capture(page, 'overview-compact');
    await page.close();
    const unpaired = await context.newPage();
    try {
      await unpaired.addInitScript(installBridge, { indexed, now, readerError: 'Reader missing' });
      await unpaired.goto(origin);
      await unpaired.getByText('Reader missing').waitFor();
      assert.equal(await unpaired.getByRole('button', { name: /Fast NTFS|monitor/i }).count(), 0);
      await unpaired.getByRole('button', { name: 'Standard scan' }).first().waitFor();
    } finally { await unpaired.close(); }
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

  await button(/tree\s*map/i).click();
  await capture(page, 'treemap');
  await button(/\bcompare daily scans\b/i).click();
  await page.getByRole('dialog').getByText('North Coast', { exact: true }).waitFor();
  await capture(page, 'compare');
  await page.keyboard.press('Escape');
  await button(/^Sunburst$/i).click();
  await checkInteractions(page);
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
      executablePath, headless: true, viewport: large, deviceScaleFactor: process.argv[3] === '--demo' ? 3 : 1,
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
    if (process.argv[3] === '--demo') {
      const { render } = await import('./demo.mjs');
      await render(context, server.origin, now, output);
    } else {
      await exercise(context, server.origin, false);
      await exercise(context, server.origin, true);
      await checkSettings(context, server.origin, now, compact);
    }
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
