// Capture the real React controls at 3×, then composite at exact frame times.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { installBridge } from './bridge.mjs';
import { score } from './score.mjs';
import { compose } from './timeline.mjs';

async function capture(context, origin, now) {
  const app = await context.newPage();
  await app.setViewportSize({ width: 940, height: 620 });
  await app.clock.setFixedTime(now);
  await app.addInitScript(installBridge, { indexed: true, journal: false, now });
  await app.goto(origin);
  const button = name => app.getByRole('button', { name, exact: true });
  const map = app.getByRole('application');
  await app.getByRole('option', { name: /^Studio Projects/ }).waitFor();
  const still = async locator => {
    await app.evaluate(async () => {
      await document.fonts.ready;
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    });
    const image = await locator.screenshot({ animations: 'disabled', caret: 'hide' });
    return `data:image/png;base64,${image.toString('base64')}`;
  };
  const icons = await app.locator('.brand svg').evaluateAll(nodes => nodes.map(node => {
    const svg = node.cloneNode(true);
    svg.setAttribute('stroke', '#77b4ff');
    svg.setAttribute('width', '160');
    svg.setAttribute('height', '160');
    return `data:image/svg+xml,${encodeURIComponent(svg.outerHTML)}`;
  }));
  const images = { logo: icons[0], lock: icons[1], sun: await still(map) };
  const box = await map.boundingBox();
  const point = [box.x + box.width / 2 + 45, box.y + box.height / 2 - 24];
  await app.mouse.move(...point);
  await app.locator('.orbit-diskmap-name').filter({ hasText: 'Studio Projects' }).waitFor();
  images.info = await still(app.locator('.orbit-diskmap-card'));
  await app.mouse.dblclick(...point);
  await app.getByRole('heading', { name: 'Studio Projects', level: 1 }).waitFor();
  await button('Treemap').click();
  await app.getByRole('application', { name: /^Disk treemap:/ }).waitFor();
  const main = app.locator('main');
  images.tiles = await still(main);
  await app.getByRole('combobox', { name: 'Search scope' }).selectOption('all');
  const search = app.getByRole('searchbox');
  await search.focus();
  images.scope = await still(main);
  const input = await search.boundingBox();
  const area = await main.boundingBox();
  for (const [i, char] of [...'.mov'].entries()) {
    await search.pressSequentially(char);
    images[`key${i}`] = await still(main);
  }
  await app.locator('.file-list[aria-busy="false"]').getByRole('option', { name: /^Inlet\.mov/ }).waitFor();
  await app.getByRole('heading', { name: 'Sunset.mov' }).waitFor();
  const clips = await app.getByRole('listbox').getByRole('option').evaluateAll(rows => rows.map(row =>
    [row.children[0].textContent, row.children[1].textContent]));
  assert.deepEqual(clips, [['Sunset.mov', '28.22 GiB'], ['Inlet.mov', '21.00 GiB']]);
  images.results = await still(main);
  await app.setViewportSize({ width: 940, height: 522 });
  await button('Settings').click();
  await button('MCP setup').click();
  const share = app.getByRole('checkbox', { name: 'Share O:' });
  const setup = app.locator('.settings-content');
  await share.waitFor();
  const check = await share.boundingBox(), panel = await setup.boundingBox();
  images.chooser = await still(setup);
  await share.check();
  images.selected = await still(setup);
  await app.close();
  return { images, clips, dpr: 3, inputY: input.y - area.y, target: [check.x + 8 - panel.x, check.y + 8 - panel.y] };
}

export async function render(context, origin, now, output) {
  const work = join(output, 'work');
  await mkdir(work, { recursive: true });
  const assets = await capture(context, origin, now);
  const stage = await context.newPage();
  await stage.evaluate(compose, assets);
  const fps = 30, duration = 20;
  const review = process.argv.includes('--stills');
  const frames = review ? [0, 1.9, 2.82, 3, 3.23, 4.5, 6, 6.8, 7.23, 8.7, 10, 10.2, 11.7, 13, 13.25, 14, 16.3, 17, 17.23, 18.3, 19.75, 19.99]
    .map(s => Math.min(fps * duration - 1, Math.round(s * fps))) : Array.from({ length: fps * duration }, (_, i) => i);
  for (const frame of frames) {
    const data = await stage.evaluate(t => window.paint(t), frame / fps);
    await writeFile(join(work, `${String(frame).padStart(3, '0')}.png`), Buffer.from(data.split(',')[1], 'base64'));
  }
  await stage.close();
  if (review) return console.log(`Review ${frames.length} frames in ${work}`);
  await writeFile(join(work, 'mix.f32'), score(duration));
  const encode = args => execFileSync(process.env.FFMPEG ?? 'ffmpeg', ['-hide_banner', '-loglevel', 'error', '-y', ...args]);
  const video = ['-framerate', String(fps), '-i', join(work, '%03d.png')];
  encode([...video, '-f', 'f32le', '-ar', '48000', '-ac', '2', '-i', join(work, 'mix.f32'),
    '-t', String(duration), '-c:v', 'libx264', '-threads', '6', '-crf', '16', '-pix_fmt', 'yuv420p',
    '-c:a', 'aac', '-b:a', '192k', '-movflags', '+faststart', join(output, 'brag.mp4')]);
  encode(['-i', join(work, '000.png'), '-q:v', '2', join(output, 'brag.jpg')]);
  const scale = 'fps=15,scale=896:504:flags=lanczos';
  const palette = join(work, 'palette.png');
  encode([...video, '-vf', `${scale},palettegen=max_colors=224`, '-frames:v', '1', palette]);
  encode([...video, '-i', palette, '-lavfi', `[0:v]${scale}[v];[v][1:v]paletteuse=dither=none:diff_mode=rectangle`,
    '-loop', '0', join(output, 'orbit.gif')]);
  console.log(`Wrote ${frames.length} frames at ${fps} fps, ${duration} seconds.`);
}
