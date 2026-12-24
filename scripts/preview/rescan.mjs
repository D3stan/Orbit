import assert from 'node:assert/strict';
import { installBridge } from './bridge.mjs';

export async function checkRescanRequests(preview) {
  const page = await preview.context().newPage();
  try {
    const now = Date.UTC(2026, 3, 21, 13, 30);
    await page.addInitScript(installBridge, { indexed: true, now, journal: false, scanError: 'Administrator access cancelled.' });
    await page.goto(preview.url());
    await page.getByRole('option', { name: /^Studio Projects/ }).waitFor();
    const target = await page.evaluate(async () => {
      const bridge = window.__TAURI_INTERNALS__;
      const invoke = bridge.invoke;
      const catalog = await invoke('locations');
      const { volume, scanned, journal } = catalog.scans[0];
      window.fixture = { catalog, scans: [] };
      bridge.invoke = async (cmd, args) => {
        if (cmd === 'locations') {
          if (window.fixture.defer) await new Promise(resolve => { window.fixture.release = resolve; });
          return structuredClone(catalog);
        }
        if (cmd === 'scan') {
          window.fixture.scans.push(args);
          if (!args.fast) await new Promise(resolve => { window.fixture.finish = resolve; });
        }
        return invoke(cmd, args);
      };
      return { journal, scanned, volume, orbitRequest: 'rescan' };
    });
    const scans = () => page.evaluate(() => window.fixture.scans);
    const open = page.getByRole('button', { name: 'Review rescan request' });
    const dialog = page.getByRole('dialog', { name: 'Review rescan request' });
    const input = dialog.getByRole('textbox', { name: 'Rescan request JSON' });
    const button = name => dialog.getByRole('button', { name, exact: true });
    const review = button('Review request');
    const start = button('Start standard scan');
    const approve = button('Continue to approval');
    const error = pattern => dialog.getByRole('alert').filter({ hasText: pattern }).waitFor();
    async function submit(value) {
      await input.fill(typeof value === 'string' ? value : JSON.stringify(value));
      await review.click();
    }

    await open.click();
    assert.ok(await review.isDisabled());
    for (const value of ['{', 'null', [target], { ...target, watch: true }, { ...target, journal: 0 },
      { ...target, orbitRequest: 'scan' }, { ...target, scanned: String(target.scanned) },
      JSON.stringify(target).replace('{', '{"volume":"C:",'), JSON.stringify(target).replace(target.scanned, `${target.scanned}.00000001`),
      { ...target, volume: 'O:\\..\\Other' }]) {
      await submit(value);
      await error(/Unrecognized/);
    }
    await submit({ ...target, volume: 'O:\\Documents' });
    await error(/no saved scan/);
    await submit({ ...target, scanned: target.scanned - 1 });
    await error(/has changed/);
    await submit({ ...target, journal: true });
    await error(/has changed/);
    await input.fill(JSON.stringify(target));
    await input.press('Enter');
    assert.equal(await start.count(), 0);
    await review.click();
    await dialog.getByText('O:\\', { exact: true }).waitFor();
    await dialog.getByText('Standard · One scan').waitFor();
    await dialog.getByText('2026-04-21 12:30:00 UTC').waitFor();
    await dialog.getByText(/existing MCP access/).waitFor();
    await start.press('Enter');
    await button('Cancel').click();
    await open.click();
    assert.equal(await input.inputValue(), '');

    // A folder need not be a smart location. Cancelling a pending check must discard its result.
    const folder = 'O:\\Studio Projects\\Sky Atlas';
    await page.evaluate(volume => {
      const { scans } = window.fixture.catalog;
      scans.push({ ...scans[0], volume });
    }, folder);
    await submit({ ...target, volume: folder });
    await dialog.getByText(folder, { exact: true }).waitFor();
    await page.evaluate(() => { window.fixture.defer = true; });
    await start.click();
    await button('Checking…').waitFor();
    await page.keyboard.press('Escape');
    await dialog.waitFor({ state: 'hidden' });
    await page.evaluate(() => { window.fixture.defer = false; window.fixture.release(); });
    assert.deepEqual(await scans(), []);
    await open.click();

    // The saved scan can change between review and consent, even with Orbit idle.
    await submit(target);
    await start.waitFor();
    await page.evaluate(() => { window.fixture.catalog.scans[0].journal = true; });
    await start.click();
    await error(/has changed/);
    const fast = { ...target, journal: true };
    await page.evaluate(() => { window.fixture.catalog.scans[0].estimated = true; });
    await submit(fast);
    await error(/Estimates/);
    await page.evaluate(() => {
      window.fixture.catalog.scans[0].estimated = false;
      window.fixture.catalog.readerError = 'Missing reader';
    });
    await submit(fast);
    await error(/unavailable/);
    assert.deepEqual(await scans(), []);
    await page.evaluate(() => { window.fixture.catalog.readerError = null; });
    await submit(fast);
    await dialog.getByText(/Administrator access required/).waitFor();
    await dialog.getByText(/including protected folders/).waitFor();
    await approve.click();
    await page.getByRole('alert').filter({ hasText: 'Administrator access cancelled.' }).waitFor();
    const attempt = { volume: 'O:', fast: true, force: false, watch: false, expectedScan: target.scanned };
    assert.deepEqual(await scans(), [attempt]);

    await page.evaluate(() => { window.fixture.catalog.scans[0].journal = false; });
    await page.getByRole('navigation', { name: 'Drives and folders' }).getByRole('button', { name: /^Documents/ }).click();
    await open.click();
    await submit(target);
    await start.click();
    await dialog.waitFor({ state: 'hidden' });
    assert.ok(await open.isDisabled());
    assert.deepEqual(await scans(), [attempt, { ...attempt, fast: false }]);
    await page.evaluate(() => window.fixture.finish());
    await page.getByRole('heading', { name: 'Studio SSD (O:)', level: 1 }).waitFor();
    await page.getByRole('option', { name: /^Studio Projects/ }).waitFor();
    assert.equal(await page.getByRole('alert').count(), 0);
  } finally { await page.close(); }
}
