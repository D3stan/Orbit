// Serialized into a blank page. All positions are in 1080p output pixels.
export async function compose({ images, clips, dpr, inputY, target }) {
  const canvas = document.createElement('canvas');
  canvas.width = 1920;
  canvas.height = 1080;
  const ctx = canvas.getContext('2d', { alpha: false });
  ctx.imageSmoothingQuality = 'high';
  await Promise.all(Object.entries(images).map(async ([key, url]) => {
    const img = new Image();
    img.src = url;
    await img.decode();
    images[key] = img;
  }));
  await document.fonts.ready;
  const ink = '#f5f7fd', blue = '#80baff', teal = '#62dccb', sub = '#bcc4d1';
  const x = 802, y = 136, width = 1032, height = 808;
  const cx = x + width / 2, cy = 540;
  const scale = width * dpr / images.tiles.width;
  const setupScale = width * dpr / images.chooser.width;
  const zoom = 3.48;
  const focus = [cx + 45 * zoom, cy - 24 * zoom];
  const check = [x + target[0] * setupScale, cy + (target[1] - images.chooser.height / (2 * dpr)) * setupScale];
  const mix = (a, b, u) => a + (b - a) * u;
  const ease = u => u < 0.5 ? 4 * u ** 3 : 1 - 4 * (1 - u) ** 3;
  const clamp = u => Math.max(0, Math.min(1, u));
  const layer = (alpha, draw) => {
    if (alpha <= 0) return;
    ctx.save(); ctx.globalAlpha *= alpha; draw(); ctx.restore();
  };
  function box(left, top, w, h, r, fill, border) {
    ctx.beginPath(); ctx.roundRect(left, top, w, h, r);
    if (fill) { ctx.fillStyle = fill; ctx.fill(); }
    if (border) { ctx.strokeStyle = border; ctx.lineWidth = 2; ctx.stroke(); }
  }
  function text(value, left, top, size, weight = 400, color = ink, spacing = 0, right = false) {
    ctx.font = `${weight} ${size}px "Segoe UI Variable Display", "Segoe UI", sans-serif`;
    ctx.textAlign = right ? 'right' : 'left';
    ctx.letterSpacing = `${spacing}px`;
    ctx.fillStyle = color; ctx.fillText(value, left, top);
  }
  function picture(key, left, top, s) {
    const img = images[key];
    ctx.drawImage(img, left, top, img.width * s / dpr, img.height * s / dpr);
  }
  function circle(left, top, r, stroke, line = 2) {
    ctx.beginPath(); ctx.arc(left, top, r, 0, 2 * Math.PI);
    if (stroke) { ctx.lineWidth = line; ctx.strokeStyle = stroke; ctx.stroke(); }
  }
  const intro = ['DISK SPACE', 'Where did', '267 GiB go?', 'Studio Projects uses 35%', 'of this drive’s data.', blue];
  const scenes = [
    [0, 3, intro],
    [3, 6, ['TREEMAP', 'Inside Studio', 'Projects', 'North Coast takes up', '58.40 GiB on its own.', blue]],
    [6, 10, ['SEARCH', 'Two clips.', '49.22 GiB.', 'Search the whole scan', 'for .mov files.', teal]],
    [10, 13, ['MCP SETUP', 'Choose what', 'to share.', 'Select a saved scan for', 'your agent to query.', blue]],
    [13, 17, ['AGENT EXAMPLE', 'Ask about', 'the scan.', 'Orbit shares file details.', 'Contents stay private.', teal]],
    [17, 19.55, ['WINDOWS', 'Orbit', 'for Windows', 'Build the preview from', 'github.com/D3stan/Orbit', blue]],
    [19.55, 21, intro],
  ];
  window.paint = t => {
    const at = (from, to) => ease(clamp((t - from) / (to - from)));
    const pulse = (from, to, span) => at(from, from + span) * (1 - at(to - span, to));
    function pointer(start, hit, end, [tx, ty], dx, dy) {
      const u = at(start, hit - 0.16);
      layer(pulse(start, end, 0.22), () => {
        ctx.translate(tx + dx * (1 - u), ty + dy * (1 - u) - Math.sin(u * Math.PI) * 32);
        const ring = clamp((t - hit) / 0.43);
        layer(1 - ring, () => circle(0, 0, 62 * (1 - (1 - ring) ** 3), '#f8fbff', 4 * (1 - ring)));
        const s = 1 - 0.21 * Math.sin(Math.PI * clamp((t - hit + 0.07) / 0.22));
        ctx.scale(s, s); ctx.shadowColor = '#06080f70'; ctx.shadowBlur = 9; ctx.shadowOffsetY = 4;
        const path = new Path2D('M0 0 L39 29 L22 31 L31 50 L22 55 L12 35 L0 48 Z');
        ctx.fillStyle = '#fff'; ctx.strokeStyle = '#11151e'; ctx.lineJoin = 'round'; ctx.lineWidth = 4;
        ctx.fill(path); ctx.stroke(path);
      });
    }
    ctx.fillStyle = '#15181f'; ctx.fillRect(0, 0, 1920, 1080);
    ctx.fillStyle = '#191a1e'; ctx.fillRect(725, 0, 1195, 1080);
    const reveal = at(2.68, 3.32), back = at(16.66, 17.34);
    const open = reveal - back;
    layer(1 - open, () => {
      const s = zoom * (1 + (t < 10 ? 0.17 : -0.18) * open);
      picture('sun', cx - images.sun.width * s / (2 * dpr), cy - images.sun.height * s / (2 * dpr), s);
      layer(pulse(1.25, 2.88, 0.25), () => {
        const top = 184 + 26 * (1 - at(1.25, 1.56));
        const h = images.info.height * 2 / dpr;
        box(758, top, 360, h, 20, '#27282d'); ctx.clip();
        picture('info', 758, top, 2);
      });
      pointer(0.45, 1.5, 2.94, focus, 262, 192);
      layer(pulse(2.46, 2.81, 0.16), () => circle(...focus, 15 + 42 * at(2.46, 2.84), '#ffffffcf', 3));
    });
    // Open at the selected blue wedge; keep the same treemap through search.
    layer(open > 0 ? 1 : 0, () => {
      if (open < 1) {
        circle(...focus, 1080 * open); ctx.clip();
      }
      box(x, y, width, height, 34, '#202125'); ctx.clip();
      const settings = at(9.67, 10.33), example = at(12.68, 13.32);
      if (settings < 1) {
        // Keep both tile names above the results and crop the status strip.
        const offset = at(5.55, 6.45) * (images.tiles.height * scale / dpr - height - 104);
        const top = y - offset - 105 * settings;
        const typed = Math.floor((t - 6.75) * 8);
        picture(t < 6.5 ? 'tiles' : t < 7.5 ? 'scope' : 'results', x, top, scale);
        if (typed >= 0 && t < 7.5) layer(1, () => {
          ctx.beginPath(); ctx.rect(x, top + (inputY - 2) * scale, width, 68); ctx.clip();
          picture(`key${Math.min(3, typed)}`, x, top, scale);
        });
        pointer(5.58, 6.5, 6.98, [x + 192, top + (inputY + 14) * scale], 356, -174);
        if (t > 7.5) for (let i = 0; i < 2; ++i) {
          const a = 7.5 + i * 0.25;
          layer(pulse(a, a + 1.4, 0.24), () => {
            box(x + width * 0.417, top + (435 + i * 29) * scale, 180, 53, 10, '#ffffff0c', '#b1f4e4');
          });
        }
      }
      if (settings > 0 && example < 1) layer(1, () => {
        ctx.translate(-example * 215, (1 - settings) * height);
        box(x, y, width, height, 34 * (1 - settings), '#222328'); ctx.clip();
        ctx.beginPath(); ctx.rect(x + 3, y, width - 6, height); ctx.clip();
        picture(t < 11.5 ? 'chooser' : 'selected', x, cy - images.chooser.height * setupScale / (2 * dpr), setupScale);
        pointer(10.38, 11.5, 12.49, check, 488, 164);
      });
      if (example > 0) layer(1, () => {
        ctx.translate((1 - example) * width, 0);
        box(x, y, width, height, 0, '#202329');
        const appear = (start, draw) => {
          const u = at(start, start + 0.33);
          layer(u, () => { ctx.translate(0, 24 * (1 - u)); draw(); });
        };
        ctx.drawImage(images.logo, x + 64, y + 59, 44, 44);
        text('Orbit MCP', x + 126, y + 94, 37, 600);
        appear(13.05, () => {
          box(x + 164, y + 159, width - 226, 110, 27, '#2b466a');
          text('Which .mov files are largest on O:?', x + 208, y + 229, 44, 500);
        });
        appear(13.55, () => text('orbit_find   /   O:   /   .mov', x + 68, y + 362, 34, 500, blue));
        clips.forEach(([name, size], i) => appear(14 + i * 0.25, () => {
          const line = y + 467 + i * 91;
          text(name, x + 68, line, 42, 500); text(size, x + width - 68, line, 42, 600, teal, 0, true);
          box(x + 68, line + 27, width - 136, 2, 0, '#ffffff1a');
        }));
        appear(14.75, () => {
          text('Total', x + 68, y + 681, 44, 600);
          text('49.22 GiB', x + width - 68, y + 681, 54, 650, ink, -1, true);
        });
      });
      box(x, y, width, height, 34, null, '#ffffff2c');
    });
    ctx.fillStyle = '#13161c'; ctx.fillRect(0, 0, 725, 1080);
    ctx.fillStyle = '#ffffff0c'; ctx.fillRect(724, 0, 1, 1080);
    ctx.drawImage(images.logo, 86, 79, 70, 70); text('Orbit', 177, 135, 60, 650, ink, -2);
    ctx.drawImage(images.lock, 91, 935, 32, 32); text('Read-only disk analysis', 143, 962, 32, 450, sub);
    for (const [start, end, [label, first, second, line1, line2, accent]] of scenes) {
      if (t < start - 0.17 || t > end + 0.13) continue;
      const lines = [
        [label, 327, 29, 650, accent, 4], [first, 461, 94, 650, ink, -2.5],
        [second, 564, 94, 650, accent, -2.5], [line1, 682, 42, 420, sub, -0.6], [line2, 739, 42, 420, sub, -0.6],
      ];
      lines.forEach(([str, baseline, size, weight, color, spacing], i) => {
        const lag = i * 0.032;
        const enter = start === 0 ? 1 : at(start - 0.17 + lag, start + 0.12 + lag);
        const exit = at(end - 0.4 + lag, end - 0.17 + lag);
        layer(enter * (1 - exit), () => text(str, 88, baseline + 34 * (1 - enter - exit), size, weight, color, spacing));
      });
    }
    return canvas.toDataURL('image/png');
  };
}
