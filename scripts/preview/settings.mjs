import assert from 'node:assert/strict';
import { installBridge } from './bridge.mjs';

const executable = 'C:\\Orbit Tools\\orbit-mcp.exe';
const indexDir = "O:\\Pat's $index & data\\Orbit";
const scanError = 'A readable USN journal is required for safe fast scans. Use a standard scan instead.';
const button = (scope, name) => scope.getByRole('button', { name, exact: true });
const settings = page => page.getByRole('dialog', { name: 'Settings' });
const generate = dialog => button(dialog, 'Generate configuration');
const share = dialog => dialog.getByRole('checkbox', { name: 'Share O:', exact: true });
const consent = dialog => dialog.getByRole('checkbox', { name: 'Allow Fast indexes' });
const exclude = dialog => dialog.getByRole('textbox', { name: /^Exclude folders/ });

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

async function checkConfiguration(dialog, args, override, commandArgs = '') {
  async function checkCopy(expected, command = false) {
    const config = dialog.getByRole('textbox', { name: command ? 'PowerShell command' : 'MCP configuration' });
    const text = await config.inputValue();
    assert.deepEqual(command ? text : JSON.parse(text), expected);
    assert.equal(await config.isEditable(), false);
    await button(dialog, command ? 'Copy command' : 'Copy configuration').click();
    await dialog.getByRole('status').filter({ hasText: 'Copied to clipboard' }).waitFor();
    assert.equal(await config.evaluate(() => window.copied), text);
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
  await button(dialog, 'Claude Code').click();
  const envOption = override ? " --env 'ORBIT_STORE_DIR=O:\\Pat''s $index & data\\Orbit'" : '';
  await checkCopy(`claude mcp add${envOption} --transport stdio orbit -- '${executable}'${commandArgs}`, true);
  assert.ok(await dialog.locator('.settings-content').evaluate(el => el.scrollWidth <= el.clientWidth));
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
  await checkConfiguration(dialog, ['--share', 'O:'], null, " --share 'O:'");

  await button(dialog, 'Back to scans').click();
  await dialog.getByText(/Growth comparisons are unavailable/).waitFor();
  for (const invalid of ['O:', 'O:\\', 'P:\\Private', '\\\\server\\share', 'Private', 'O:Private',
    'O:\\Private\\..\\Public', 'O:/./Private', 'O:\\Private:stream', 'O:\\Private.', 'O:\\Private ',
    'O:\\Folder\\CON.txt', 'O:\\NUL', 'O:\\*', 'O:\\A?B', 'O:\\A|B', 'O:\\A"B', 'O:\\A\\\\B']) {
    await exclude(dialog).fill(`O:\\Private\n${invalid}`);
    assert.match(await dialog.getByRole('alert').innerText(), /^Line 2:/, invalid);
    assert.ok(await generate(dialog).isDisabled(), invalid);
  }
  const second = "O:\\Pat's & Sam’s; $(name) `data`";
  const input = `O:\\Private\n${second}`;
  await exclude(dialog).fill(input);
  await share(dialog).uncheck();
  assert.equal(await exclude(dialog).inputValue(), input);
  assert.ok(await generate(dialog).isDisabled());
  assert.match(await dialog.getByRole('alert').innerText(), /inside a selected scan/);
  await share(dialog).check();
  assert.equal(await dialog.getByRole('alert').count(), 0);
  assert.ok(await dialog.locator('.settings-content').evaluate(el => el.scrollWidth <= el.clientWidth));
  await checkConfiguration(dialog, ['--share', 'O:', '--exclude', 'O:\\Private', '--exclude', second], null,
    " --share 'O:' --exclude 'O:\\Private' --exclude 'O:\\Pat''s & Sam’’s; $(name) `data`'");

  // A denied clipboard write should leave the entire preview selected for manual copying.
  await page.evaluate(() => {
    navigator.clipboard.writeText = async () => { throw new DOMException('Denied', 'NotAllowedError'); };
  });
  for (const client of ['Claude Code', 'Generic MCP']) {
    await button(dialog, client).click();
    await button(dialog, client === 'Claude Code' ? 'Copy command' : 'Copy configuration').click();
    await dialog.getByRole('status').filter({ hasText: 'Ctrl+C' }).waitFor();
    assert.ok(await dialog.getByRole('textbox').evaluate(text => document.activeElement === text &&
      text.selectionStart === 0 && text.selectionEnd === text.value.length));
  }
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
  await checkConfiguration(dialog, ['--share', 'O:', '--include-elevated'], indexDir, " --share 'O:' --include-elevated");
  await button(dialog, 'Back to scans').click();
  await exclude(dialog).fill('O:\\Private');
  assert.equal(await consent(dialog).isChecked(), false);
  assert.ok(await generate(dialog).isDisabled());
  await consent(dialog).check();
  await checkConfiguration(dialog, ['--share', 'O:', '--exclude', 'O:\\Private', '--include-elevated'], indexDir,
    " --share 'O:' --exclude 'O:\\Private' --include-elevated");
  await button(dialog, 'Back to scans').click();
  assert.equal(await exclude(dialog).inputValue(), 'O:\\Private');
  await exclude(dialog).fill('');
  assert.equal(await consent(dialog).isChecked(), false);
  assert.ok(await generate(dialog).isDisabled());
  await button(dialog, 'Close').click();
  await openWizard(page);
}

async function checkFolderScope(page) {
  // Add a second index to the synthetic catalog only, keeping O: as the current scan.
  await page.getByRole('listbox', { name: 'Files and folders' }).waitFor();
  const volume = "O:\\Pat's work\\Reports";
  await page.evaluate(folder => {
    const bridge = window.__TAURI_INTERNALS__;
    const invoke = bridge.invoke;
    bridge.invoke = async (cmd, args) => {
      const result = await invoke(cmd, args);
      if (cmd === 'locations') result.scans.push({ ...result.scans[0], volume: folder });
      return result;
    };
  }, volume);
  await button(page, 'Refresh locations').click();
  await page.getByTitle(volume, { exact: true }).waitFor();
  const dialog = await openWizard(page);
  await dialog.getByRole('checkbox', { name: `Share ${volume}` }).check();
  await exclude(dialog).fill(`${volume}2\\Private`);
  assert.ok(await generate(dialog).isDisabled(), 'A sibling prefix cannot count as a descendant');
  await share(dialog).check();
  for (const path of [volume.toLowerCase(), "O:\\Pat's work"]) {
    await exclude(dialog).fill(path);
    assert.match(await dialog.getByRole('alert').innerText(), /entire selected scan/);
    assert.ok(await generate(dialog).isDisabled());
  }
  await share(dialog).uncheck();
  await exclude(dialog).fill(`${volume}\\Drafts`);
  await checkConfiguration(dialog, ['--share', volume, '--exclude', `${volume}\\Drafts`], null,
    " --share 'O:\\Pat''s work\\Reports' --exclude 'O:\\Pat''s work\\Reports\\Drafts'");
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
  await scenario({ indexed: true, journal: false }, checkFolderScope);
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
