import assert from 'node:assert/strict';
import { installBridge } from './bridge.mjs';

const executable = 'C:\\Orbit Tools\\orbit-mcp.exe';
const indexDir = 'O:\\Custom index\\Orbit';
const scanError = 'A readable USN journal is required for safe fast scans. Use a standard scan instead.';
const button = (scope, name) => scope.getByRole('button', { name, exact: true });
const settings = page => page.getByRole('dialog', { name: 'Settings' });
const generate = dialog => button(dialog, 'Generate configuration');
const share = dialog => dialog.getByRole('checkbox', { name: 'Share O:', exact: true });
const consent = dialog => dialog.getByRole('checkbox', { name: 'Allow Fast indexes' });

async function checkDisplay(page) {
  const dialog = settings(page);
  const remember = dialog.getByRole('checkbox', { name: 'Remember layout' });
  const divider = page.getByRole('separator', { name: 'Resize map' });
  const inspector = page.getByRole('complementary', { name: 'Inspector' });
  const sunburst = page.getByRole('application', { name: /^Disk sunburst:/ });
  const treemap = page.getByRole('application', { name: /^Disk treemap:/ });
  await sunburst.waitFor();
  assert.equal(await page.title(), 'Orbit');
  await button(page, 'Settings').click();
  assert.ok(await dialog.getByRole('radio', { name: 'Sunburst' }).isChecked());
  assert.equal(await remember.isChecked(), false);
  await dialog.getByRole('radio', { name: 'Treemap' }).check();
  await remember.check();
  await page.keyboard.press('Escape');
  await treemap.waitFor();
  await button(page, 'Toggle inspector').click();
  await divider.press('ArrowDown');
  // A toolbar switch is temporary; the saved map and layout should win on reload.
  await button(page, 'Sunburst').click();
  await sunburst.waitFor();
  await page.reload();
  await treemap.waitFor();
  assert.equal(await divider.getAttribute('aria-valuenow'), '59');
  assert.equal(await inspector.count(), 0);
  // Simulate an upgrade. Reset below must also take precedence over the old entry.
  await page.evaluate(() => {
    localStorage.setItem('orbit.v2.display', localStorage.getItem('orbit.display'));
    localStorage.removeItem('orbit.display');
  });
  await page.reload();
  await treemap.waitFor();
  assert.equal(await divider.getAttribute('aria-valuenow'), '59');
  assert.equal(await inspector.count(), 0);
  assert.ok(await page.evaluate(() => localStorage.getItem('orbit.display')));
  await page.keyboard.press('Control+,');
  assert.ok(await remember.isChecked());
  await button(dialog, 'Reset display').click();
  await button(dialog, 'Close').click();
  await page.reload();
  await sunburst.waitFor();
  await inspector.waitFor();
  assert.equal(await divider.getAttribute('aria-valuenow'), '56');
}

async function checkConfiguration(dialog, args, override) {
  const config = dialog.getByRole('textbox', { name: 'MCP configuration' });
  async function checkCopy(expected) {
    const json = await config.inputValue();
    assert.deepEqual(JSON.parse(json), expected);
    assert.equal(await config.isEditable(), false);
    await button(dialog, 'Copy configuration').click();
    await dialog.getByRole('status').filter({ hasText: 'Copied to clipboard' }).waitFor();
    assert.equal(await config.evaluate(() => window.copied), json);
  }
  await generate(dialog).click();
  await button(dialog, 'OpenCode').click();
  const env = { ORBIT_STORE_DIR: override };
  const orbit = { type: 'local', protocol: 'legacy', command: [executable, ...args] };
  if (override) orbit.environment = env;
  await checkCopy({ $schema: 'https://opencode.ai/config.json', mcp: { servers: { orbit } } });
  await button(dialog, 'Generic MCP').click();
  const generic = { command: executable, args };
  if (override) generic.env = env;
  await checkCopy({ mcpServers: { orbit: generic } });
}

async function openWizard(page) {
  const dialog = settings(page);
  await button(page, 'Settings').click();
  await button(dialog, 'MCP setup').click();
  await dialog.getByText('No scans selected', { exact: true }).waitFor();
  assert.equal(await share(dialog).isChecked(), false);
  assert.equal(await consent(dialog).count(), 0);
  return dialog;
}

async function checkGuideAndStandard(page) {
  const dialog = settings(page);
  await button(page, 'Get started').click();
  await dialog.getByRole('heading', { name: 'Your first scan' }).waitFor();
  await button(dialog, 'Set up MCP').click();
  await dialog.getByText('No indexed scans yet').waitFor();
  await checkConfiguration(dialog, []);
  await page.keyboard.press('Escape');

  // The synthetic bridge rejects Fast before publishing any scan. Standard must still work.
  const options = page.getByRole('complementary', { name: 'Scan options' });
  await options.getByRole('button', { name: /Fast NTFS scan/ }).click();
  await button(page.getByRole('dialog'), 'Continue to approval').click();
  await page.getByRole('alert').filter({ hasText: scanError }).waitFor();
  await button(options, 'Standard scan').click();
  await page.getByRole('listbox', { name: 'Files and folders' }).waitFor();
  assert.equal(await page.getByRole('alert').count(), 0);
  await openWizard(page);
  await dialog.getByRole('group', { name: 'Indexed scans' }).getByText('Standard').waitFor();
  await share(dialog).check();
  assert.equal(await consent(dialog).count(), 0);
  await checkConfiguration(dialog, ['--share', 'O:']);

  // A denied clipboard write should leave the entire JSON selected for manual copying.
  await page.evaluate(() => {
    navigator.clipboard.writeText = async () => { throw new DOMException('Denied', 'NotAllowedError'); };
  });
  await button(dialog, 'Copy configuration').click();
  await dialog.getByRole('status').filter({ hasText: 'Ctrl+C' }).waitFor();
  const config = dialog.getByRole('textbox', { name: 'MCP configuration' });
  assert.ok(await config.evaluate(text => document.activeElement === text &&
    text.selectionStart === 0 && text.selectionEnd === text.value.length));
}

async function checkFast(page) {
  await checkDisplay(page);
  const dialog = await openWizard(page);
  await dialog.getByRole('group', { name: 'Indexed scans' }).getByText('Fast').waitFor();
  // Even with an existing Fast index, the default configuration must share nothing.
  await checkConfiguration(dialog, [], indexDir);
  await button(dialog, 'Back to scans').click();
  await share(dialog).check();
  assert.equal(await consent(dialog).isChecked(), false);
  assert.ok(await generate(dialog).isDisabled());
  await consent(dialog).check();
  assert.ok(await generate(dialog).isEnabled());
  await share(dialog).uncheck();
  await share(dialog).check();
  assert.equal(await consent(dialog).isChecked(), false, 'Scope changes must clear Fast consent');
  assert.ok(await generate(dialog).isDisabled());
  await consent(dialog).check();
  await checkConfiguration(dialog, ['--share', 'O:', '--include-elevated'], indexDir);
  await button(dialog, 'Close').click();
  await openWizard(page);
}

async function checkMissingExecutable(page) {
  await page.getByRole('listbox', { name: 'Files and folders' }).waitFor();
  const dialog = await openWizard(page);
  await dialog.getByRole('alert').getByText(executable, { exact: true }).waitFor();
  assert.ok(await generate(dialog).isDisabled());
  await share(dialog).check();
  await consent(dialog).check();
  assert.ok(await generate(dialog).isDisabled());
  await button(dialog, 'Check again').click();
  await dialog.getByRole('alert').getByText(executable, { exact: true }).waitFor();
  assert.ok(await generate(dialog).isDisabled());
  assert.equal(await button(dialog, 'Copy configuration').count(), 0);
}

export async function checkSettings(context, origin, now, compact) {
  async function scenario(options, check) {
    const page = await context.newPage();
    try {
      if (!options.indexed) await page.setViewportSize(compact);
      await page.clock.setFixedTime(now);
      await page.addInitScript(installBridge, { now, ...options });
      // Capture writes in this page only. Never read or replace the system clipboard.
      await page.addInitScript(() => {
        Object.defineProperty(navigator, 'clipboard', {
          value: { async writeText(text) { window.copied = text; } },
        });
      });
      await page.goto(origin);
      await check(page);
    } finally { await page.close(); }
  }
  await scenario({ indexed: false, journal: false, scanError }, checkGuideAndStandard);
  await scenario({ indexed: true, indexDir }, checkFast);
  await scenario({ indexed: true, mcpAvailable: false }, checkMissingExecutable);
  await scenario({ indexed: true, estimated: true }, async page => {
    await page.getByText(/Local estimate\. The journal/).waitFor();
    await page.getByRole('option', { name: /^Studio Projects/ }).waitFor();
    assert.ok(await button(page, 'Compare daily scans').isDisabled());
    await button(page, 'Scan options').click();
    const options = page.getByRole('dialog');
    assert.ok(await button(options, 'Monitor changes…').isDisabled());
    assert.ok(await button(options, 'Fast NTFS scan…').isEnabled());
    await page.keyboard.press('Escape');
    const dialog = await openWizard(page);
    assert.ok(await share(dialog).isDisabled());
    await checkConfiguration(dialog, []);
    await page.keyboard.press('Escape');
    await page.keyboard.press('F5');
    await page.getByRole('dialog', { name: 'Fast NTFS scan of O:' }).waitFor();
    await page.keyboard.press('Escape');
  });
}
