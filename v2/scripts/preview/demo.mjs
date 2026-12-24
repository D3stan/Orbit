// Compose the silent README demo from the actual React app on a fictional drive.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { installBridge } from './bridge.mjs';

export async function render(context, origin, now, output) {
  const work = join(output, 'work');
  await mkdir(work, { recursive: true });
  const app = await context.newPage();
  await app.setViewportSize({ width: 940, height: 620 });
  await app.clock.setFixedTime(now);
  await app.addInitScript(installBridge, { indexed: true, journal: false, now });
  await app.goto(origin);
  const button = name => app.getByRole('button', { name, exact: true });
  const map = app.getByRole('application');
  const projects = app.getByRole('option', { name: /^Studio Projects/ });
  await projects.waitFor();
  const logo = await app.locator('.brand svg').first().evaluate(svg => svg.outerHTML);
  const still = async () => {
    await app.evaluate(async () => {
      await document.fonts.ready;
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    });
    return 'data:image/png;base64,' + (await app.screenshot({ animations: 'disabled', caret: 'hide' })).toString('base64');
  };
  const whole = await still();
  const box = await map.boundingBox();
  const point = [box.x + box.width / 2 + 45, box.y + box.height / 2 - 24];
  await app.mouse.move(...point);
  await app.locator('.orbit-diskmap-name').filter({ hasText: 'Studio Projects' }).waitFor();
  const hovered = await still();
  await app.mouse.dblclick(...point);
  await app.getByRole('heading', { name: 'Studio Projects', level: 1 }).waitFor();
  await button('Treemap').click();
  await app.getByRole('application', { name: /^Disk treemap:/ }).waitFor();
  const treemap = await still();
  await app.getByRole('combobox', { name: 'Search scope' }).selectOption('all');
  const search = app.getByRole('searchbox');
  await search.fill('.mov');
  await app.getByRole('heading', { name: 'Sunset.mov' }).waitFor();
  const clips = await app.getByRole('listbox').getByRole('option').evaluateAll(rows => rows.map(row =>
    [row.children[0].textContent, row.children[1].textContent]));
  assert.deepEqual(clips.map(([name]) => name), ['Sunset.mov', 'Inlet.mov']);
  const results = await still();
  await app.setViewportSize({ width: 940, height: 580 });
  await button('Settings').click();
  await button('MCP setup').click();
  const share = app.getByRole('checkbox', { name: 'Share O:' });
  await share.waitFor();
  const check = await share.boundingBox();
  const chooser = await still();
  await share.check();
  const selected = await still();
  await app.close();

  // The production page stays unchanged. This second page holds only the
  // captions, a cursor and the explicitly illustrative agent interaction.
  const stage = await context.newPage();
  await stage.setViewportSize({ width: 960, height: 540 });
  await stage.setContent(`<style>
    * {box-sizing:border-box} body {margin:0; font:16px 'Segoe UI'; color:#f5f7fb; background:#121317}
    header {position:absolute; left:37px; top:39px; display:flex; align-items:center; gap:10px; font-size:25px; font-weight:600}
    header svg {color:#61a8ff; width:33px; height:33px}
    main {position:absolute;left:37px;top:158px;width:288px}
    small {color:#71b0ff;letter-spacing:2px;font-size:14px;font-weight:600}
    h1 {font-size:37px;line-height:1.12;letter-spacing:-1px;margin:14px 0 17px;font-weight:650;white-space:pre-line}
    p {font-size:19px;line-height:1.45;color:#bcc2ce;width:263px; margin:0}
    footer {position:absolute;bottom:45px;left:38px;color:#b7bfcc;font-size:15px;display:flex;align-items:center;gap:10px}
    footer::before {content:'';width:9px;height:9px;border-radius:50%;background:#47d8be}
    section {position:absolute;left:332px;top:28px;width:600px;height:484px;overflow:hidden;border-radius:18px;background:#1d1e24;outline:1px solid #373a44}
    img {position:absolute;transform-origin:0 0}
    #agent {padding:43px 36px} #agent small {color:#6cd8c6}
    #question {background:#283c58;padding:17px 20px;border-radius:16px 16px 3px 16px;margin:25px 0 37px auto;width:max-content;font-size:23px}
    code {color:#9cc7ff;font:17px Consolas} #answer {font-size:22px; margin-top:23px}
    #answer div {display:flex;justify-content:space-between;padding:15px 0;border-bottom:1px solid #353840}
    #answer b {color:#76dfcd;font-weight:600} #total {font-size:20px;color:#e1e5f0;margin-top:25px}
    #pointer {position:absolute;filter:drop-shadow(1px 2px 3px #0009)}
    #ring {position:absolute;width:42px;height:42px;border-radius:50%;background:#4999ff44;border:2px solid white;transform:translate(-50%,-50%)}
    #bar {position:absolute;display:flex;gap:6px;bottom:0;left:0;width:100%} i {flex:1;height:4px;background:#30333a}
  </style><header>${logo}Orbit</header>
  <main><small></small><h1></h1><p></p></main><footer>Read-only disk analysis</footer>
  <section><img><article id="agent"><small>EXAMPLE AGENT REPLY</small>
    <div id="question">Which .mov files are largest on O:?</div>
    <code>orbit_find({ volume: "O:", query: ".mov" })</code>
    <div id="answer">${clips.map(([name,size]) => `<div>${name}<b>${size}</b></div>`).join('')}</div>
    <div id="total">Together they account for 49.22 GiB.</div>
  </article></section><div id="ring"></div>
  <svg id="pointer" width="26" height="31" viewBox="0 0 26 31"><path d="M2 2L23 17H14L19 27L14 29L9 19L2 26Z" fill="white" stroke="#14171d" stroke-width="2" stroke-linejoin="round"/></svg>
  <div id="bar">${'<i></i>'.repeat(5)}</div>`);
  const copy = [
    ['SUNBURST', 'Where did\n267 GiB go?', 'Studio Projects accounts for 35% of the space in use.'],
    ['TREEMAP', 'Inside Studio\nProjects', 'North Coast is the largest folder at 58.40 GiB.'],
    ['SEARCH', 'Two clips.\n49.22 GiB.', 'Search the whole scan for .mov files and compare sizes.'],
    ['MCP SETUP', 'Choose what\nto share.', 'Pick a saved scan in Settings, then copy the configuration to your client.'],
    ['AGENT EXAMPLE', 'Ask about\nyour files.', 'Orbit returns indexed names and sizes. File contents stay private.'],
  ];
  const frames = [];
  async function show(id, source, [left, top, scale], duration, cursor, click = false, answer = false) {
    await stage.evaluate(async ({ id, source, left, top, scale, cursor, click, answer, copy }) => {
      const $ = selector => document.querySelector(selector);
      const img = $('img');
      img.hidden = !source;
      if (source) {
        img.src = source;
        await img.decode();
        img.style.transform = `translate(${-left * scale}px,${-top * scale}px) scale(${scale})`;
      }
      $('#agent').hidden = !!source;
      $('#answer').hidden = $('#total').hidden = !answer;
      [$('main small').textContent, $('h1').textContent, $('p').textContent] = copy;
      document.querySelectorAll('i').forEach((el,index) => el.style.background = index <= id ? '#549eff' : '#30333a');
      for (const name of ['#pointer', '#ring']) {
        const el = $(name);
        el.style.display = cursor && (click || name === '#pointer') ? 'block' : 'none';
        if (cursor) {
          el.style.left = `${332 + (cursor[0]-left)*scale}px`;
          el.style.top = `${28 + (cursor[1]-top)*scale}px`;
        }
      }
    }, { id, source, left, top, scale, cursor, click, answer, copy: copy[id] });
    const path = join(work, `orbit-${String(frames.length).padStart(2, '0')}.png`);
    await writeFile(path, await stage.screenshot());
    frames.push({ path, duration });
  }
  const chart = [197, 45, 600 / 498];
  const files = [188, 193, 600 / 516];
  const setup = [255, 70, 1];
  await show(0, whole, chart, 120);
  for (let i = 1; i <= 7; ++i) {
    const t = (1 - i/7)**2;
    await show(0, whole, chart, 6, [point[0] + 130*t, point[1] + 89*t]);
  }
  await show(0, hovered, chart, 72, point);
  await show(0, hovered, chart, 16, point, true);
  await show(1, treemap, chart, 215);
  for (const [i, y] of [60, 96, 144, 177, 193].entries()) {
    const t = (i + 1) / 5;
    await show(1, treemap, [197 - 9*t, y, chart[2] + t*(files[2] - chart[2])], 7);
  }
  await show(2, results, files, 300);
  await show(3, chooser, setup, 100);
  const target = [check.x + 8, check.y + 8];
  for (let i = 1; i <= 7; ++i) {
    const t = (1 - i/7)**2;
    await show(3, chooser, setup, 6, [target[0] + 164*t, target[1] + 68*t]);
  }
  await show(3, selected, setup, 18, target, true);
  await show(3, selected, setup, 140);
  await show(4, null, chart, 143);
  await show(4, null, chart, 357, null, false, true);
  await stage.close();
  const timed = frames.flatMap(({ path, duration }) => ['-delay', String(duration), path]);
  const palette = join(work, 'palette.png');
  // A shared palette keeps unchanged text pixel-identical between frames.
  const magick = args => execFileSync('magick', ['-limit', 'thread', '3', ...args]);
  magick([...frames.filter(f => f.duration > 40).map(f => f.path), '-append', '+dither', '-colors', '240', '-unique-colors', palette]);
  magick([...timed, '+dither', '-remap', palette, '-layers', 'Optimize', '-loop', '0', join(output, 'orbit.gif')]);
  console.log(`Wrote ${frames.length} frames, ${frames.reduce((n,f) => n+f.duration, 0)/100} seconds.`);
}
