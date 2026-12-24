import { TAU, type Layout, type Region } from './DiskMapLayout';

const palette = ['#4d96ff', '#32c6b2', '#9a7bff', '#67c985', '#ffa25e', '#ee709e', '#46b9ef', '#e5c45e'];
const background = '#191a1e';
const font = '"Segoe UI Variable Text", "Segoe UI", system-ui, sans-serif';
const units = ['B', 'KB', 'MB', 'GB', 'TB', 'PB', 'EB'];
const number = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });

export function formatBytes(bytes: number) {
  let unit = 0;
  while (bytes >= 1024 && unit < units.length - 1) {
    bytes /= 1024;
    unit++;
  }
  return `${number.format(bytes)} ${units[unit]}`;
}

export function label({ data: { item } }: Region) {
  return item ? item.name || item.path : 'Other items';
}

function mix(a: string, b: string, fraction: number) {
  const from = parseInt(a.slice(1), 16), to = parseInt(b.slice(1), 16);
  const channels = [16, 8, 0].map(shift => {
    const value = (from >> shift) & 255;
    return Math.round(value + (((to >> shift) & 255) - value) * fraction);
  });
  return `rgb(${channels.join(',')})`;
}

export function color(region: Region) {
  const { family, depth, data, nested, shape } = region;
  const hue = palette[family % palette.length];
  if (!data.item) return mix(background, depth === 1 ? '#a0a8ba' : hue, 0.34);
  if (nested && shape.kind === 'tile') return mix(background, hue, 0.41);
  if (depth <= 1) return hue;
  const variation = (data.rank * 0.618034 + 0.3) % 1;
  const tint = shape.kind === 'tile' ? 0.04 + variation * 0.3 : variation * 0.27 - depth * 0.059;
  return mix(hue, tint < 0 ? background : '#ffffff', Math.abs(tint));
}

function pathFor({ width, height }: Layout, { shape: s }: Region) {
  const path = new Path2D();
  if (s.kind === 'tile') {
    path.roundRect(s.x, s.y, s.width, s.height, s.corner);
    return path;
  }
  const x = width / 2, y = height / 2;
  const inner = s.inner + s.gap / 2, outer = s.outer - s.gap / 2;
  const sweep = s.end - s.start;
  if (sweep >= TAU - 1e-9) {
    // Separate contours keep a full ring free of a radial stroke at noon.
    path.arc(x, y, outer, 0, TAU);
    if (inner) {
      path.moveTo(x + inner, y);
      path.arc(x, y, inner, 0, -TAU, true);
    }
  } else {
    const start = s.start - Math.PI / 2, end = s.end - Math.PI / 2;
    const pad = (radius: number) => Math.min(sweep * 0.23, s.gap * 0.45 / radius);
    path.arc(x, y, outer, start + pad(outer), end - pad(outer));
    path.arc(x, y, inner, end - pad(inner), start + pad(inner), true);
  }
  path.closePath();
  return path;
}

type Context = CanvasRenderingContext2D;

function fit(ctx: Context, text: string, width: number) {
  if (ctx.measureText(text).width <= width) return text;
  const chars = Array.from(text);
  let lo = 0, hi = chars.length;
  while (lo + 1 < hi) {
    const mid = (lo + hi) >> 1;
    if (ctx.measureText(chars.slice(0, mid).join('') + '…').width <= width) lo = mid;
    else hi = mid;
  }
  return chars.slice(0, lo).join('') + '…';
}

function drawTileLabel(ctx: Context, region: Region) {
  const { shape: s, nested } = region;
  if (s.kind !== 'tile' || s.width < 36 || s.height < 18) return;
  const width = s.width - 12;
  const x = s.x + 6, y = s.y + Math.min(11, s.height / 2);
  const light = nested || !region.data.item;
  const size = formatBytes(region.data.bytes);
  ctx.font = `400 11px ${font}`;
  const sizeWidth = ctx.measureText(size).width;
  const inline = nested && width >= sizeWidth + 68;
  if (inline || (!nested && s.height >= 40 && width >= sizeWidth)) {
    ctx.fillStyle = light ? '#e0e5ef' : '#1a2030';
    ctx.fillText(size, inline ? x + width - sizeWidth : x, inline ? y : y + 16);
  }
  ctx.font = `600 ${region.depth === 1 ? 12.5 : 11.5}px ${font}`;
  ctx.fillStyle = light ? '#ffffff' : '#111622';
  ctx.fillText(fit(ctx, label(region), width - (inline ? sizeWidth + 10 : 0)), x, y);
}

function drawTotal(ctx: Context, layout: Layout, root: Region) {
  const { width, height } = layout;
  const radius = root.shape.kind === 'arc' ? root.shape.outer : Math.min(90, width * 0.45, height * 0.45);
  if (radius < 22) return;
  const total = formatBytes(root.data.bytes);
  const nameSize = Math.max(8, Math.min(15, radius * 0.23));
  let size = Math.min(25, radius * 0.35);
  ctx.font = `600 ${size}px ${font}`;
  size *= Math.min(1, radius * 1.76 / ctx.measureText(total).width);
  ctx.font = `600 ${size}px ${font}`;
  ctx.textAlign = 'center';
  ctx.fillStyle = '#f5f6fa';
  ctx.fillText(total, width / 2, height / 2 - nameSize * 0.7);
  ctx.font = `400 ${nameSize}px ${font}`;
  ctx.fillStyle = '#afb4c0';
  ctx.fillText(fit(ctx, label(root), radius * 1.55), width / 2, height / 2 + size * 0.72);
}

function prepare(canvas: HTMLCanvasElement, { width, height }: Layout, dpr: number) {
  const w = Math.round(width * dpr), h = Math.round(height * dpr);
  if (canvas.width !== w) canvas.width = w;
  if (canvas.height !== h) canvas.height = h;
  const ctx = canvas.getContext('2d');
  if (!ctx || !w || !h) return;
  ctx.setTransform(w / width, 0, 0, h / height, 0, 0);
  ctx.clearRect(0, 0, width, height);
  return ctx;
}

export function paintMap(canvas: HTMLCanvasElement, layout: Layout, dpr: number) {
  const ctx = prepare(canvas, layout, dpr);
  const root = layout.regions[0];
  if (!ctx || !root) return;
  ctx.textBaseline = 'middle';
  ctx.textAlign = 'left';
  for (const region of layout.regions) {
    if (region === root) continue;
    ctx.fillStyle = color(region);
    ctx.fill(pathFor(layout, region));
    if (region.shape.kind === 'tile') drawTileLabel(ctx, region);
  }
  if (!root.data.bytes && root.shape.kind === 'arc') {
    ctx.strokeStyle = '#30323a';
    ctx.lineWidth = Math.min(root.shape.outer * 0.35, 12);
    ctx.stroke(pathFor(layout, root));
  }
  if (root.shape.kind === 'arc' || !root.data.bytes) drawTotal(ctx, layout, root);
}

// Keep text measurement and the many static sectors off the pointer-move path.
export function paintHighlights(canvas: HTMLCanvasElement, layout: Layout, dpr: number,
  selected?: Region, active?: Region) {
  const ctx = prepare(canvas, layout, dpr);
  if (!ctx) return;
  ctx.lineJoin = 'round';
  for (const region of [selected === active ? undefined : selected, active]) {
    if (!region) continue;
    if (region.depth === 0 && region.shape.kind === 'tile') continue;
    const path = pathFor(layout, region);
    ctx.fillStyle = region === active ? '#ffffff29' : '#ffffff14';
    ctx.fill(path);
    ctx.strokeStyle = '#080b12a8';
    ctx.lineWidth = 3.5;
    ctx.stroke(path);
    ctx.strokeStyle = region === active ? '#ffffff' : '#eeeeffdb';
    ctx.lineWidth = region === active ? 1.9 : 1.6;
    ctx.stroke(path);
  }
}
