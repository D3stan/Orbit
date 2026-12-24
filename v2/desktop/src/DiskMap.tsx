import { useId, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type MouseEvent } from 'react';
import type { MapProps } from './api';
import { buildTree, hitTest, layoutMap, type Layout, type Region } from './DiskMapLayout';
import { color, formatBytes, label, paintHighlights, paintMap } from './DiskMapPaint';
import './DiskMap.css';

function useMapSize() {
  const ref = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState({ width: 0, height: 0, dpr: 1 });
  useLayoutEffect(() => {
    const host = ref.current!;
    let resolution: MediaQueryList;
    function measure() {
      const { width, height } = host.getBoundingClientRect();
      const dpr = window.devicePixelRatio || 1;
      setSize(old => old.width === width && old.height === height && old.dpr === dpr ? old : { width, height, dpr });
    }
    // Moving the window between monitors can change only the backing scale.
    function watchScale() {
      measure();
      resolution = window.matchMedia(`(resolution: ${window.devicePixelRatio}dppx)`);
      resolution.addEventListener('change', watchScale, { once: true });
    }
    watchScale();
    const observer = new ResizeObserver(measure);
    observer.observe(host);
    return () => {
      observer.disconnect();
      resolution.removeEventListener('change', watchScale);
    };
  }, []);
  return { ref, ...size };
}

function corner({ width, height }: Layout, x: number, y: number) {
  if (x > Math.min(236, Math.max(180, width * 0.26)) + 22 || y > 122) return 'left';
  if (width >= 410) return 'right';
  return height > 210 ? 'bottom' : 'right';
}

function keyboardCorner(layout: Layout, { shape: s }: Region) {
  if (s.kind === 'tile') return corner(layout, s.x + s.width / 2, s.y + 10);
  const angle = (s.start + s.end) / 2, radius = (s.inner + s.outer) / 2;
  return corner(layout, layout.width / 2 + Math.sin(angle) * radius, layout.height / 2 - Math.cos(angle) * radius);
}

function adjacent(regions: Region[], start: number, step: number) {
  for (let i = start + step; regions[i]; i += step) {
    if (regions[i].data.item) return regions[i];
  }
}

function readout(region: Region, total: number) {
  const { item, bytes } = region.data;
  const percent = 100 * bytes / total;
  const share = percent < 0.1 ? '<0.1%' : `${percent.toFixed(1)}%`;
  const kind = !region.depth ? 'Current folder' : !item ? `Grouped in ${label(region.parent!)}`
    : item.isDirectory ? 'Folder' : 'File';
  const detail = region.depth ? `${share} of current folder` : 'Go up one level';
  return { kind, name: label(region), size: formatBytes(bytes), detail };
}

type Interaction = { key: string } | { region: Region; corner: string };

export default function DiskMap({ root, items, mode, selectedId, onSelect, onOpen, onUp }: MapProps) {
  const { ref, width, height, dpr } = useMapSize();
  const base = useRef<HTMLCanvasElement>(null);
  const overlay = useRef<HTMLCanvasElement>(null);
  const firstClick = useRef<Region | null>(null);
  const helpId = useId();
  const tree = useMemo(() => buildTree(root, items), [root, items]);
  const layout = useMemo(() => layoutMap(tree, mode, width, height), [tree, mode, width, height]);
  const { regions, byId } = layout;
  const [interaction, setInteraction] = useState<Interaction>();
  const selected = selectedId !== undefined ? byId.get(selectedId) : undefined;
  const keyboard = interaction && 'key' in interaction;
  const active = keyboard ? byId.get(interaction.key) ?? regions[0]
    : interaction && interaction.region === regions[interaction.region.index] ? interaction.region : undefined;
  const position = interaction && 'corner' in interaction ? interaction.corner : active && keyboardCorner(layout, active);
  const info = active && readout(active, tree.bytes);

  useLayoutEffect(() => {
    firstClick.current = null;
    setInteraction(old => old && 'key' in old ? { key: root.id } : undefined);
  }, [root.id, root.path]);
  useLayoutEffect(() => { paintMap(base.current!, layout, dpr); }, [layout, dpr]);
  useLayoutEffect(() => {
    paintHighlights(overlay.current!, layout, dpr, selected?.depth ? selected : undefined, active);
  }, [layout, dpr, selected, active]);

  function point(event: MouseEvent<HTMLDivElement>) {
    const bounds = event.currentTarget.getBoundingClientRect();
    const x = (event.clientX - bounds.left) * width / bounds.width;
    const y = (event.clientY - bounds.top) * height / bounds.height;
    const region = hitTest(layout, x, y);
    const place = corner(layout, x, y);
    if (keyboard || region !== active || place !== position) {
      setInteraction(region ? { region, corner: place } : undefined);
    }
    return region;
  }

  function click(event: MouseEvent<HTMLDivElement>) {
    if (event.detail > 1) return;
    const region = point(event);
    firstClick.current = region ?? null;
    if (!region?.data.item) return;
    if (region.depth === 0) onUp();
    else onSelect(region.data.item);
  }

  function doubleClick(event: MouseEvent<HTMLDivElement>) {
    const region = point(event);
    const first = firstClick.current;
    firstClick.current = null;
    if (region?.depth && region.data.item?.isDirectory && first?.depth &&
        first.data.item?.id === region.data.item.id && first.data.item.path === region.data.item.path) {
      onOpen(region.data.item);
    }
  }

  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey || !regions.length) return;
    const current = keyboard && active ? active : selected ?? regions[0];
    const item = current.data.item!;
    let next: Region | undefined;
    switch (event.key) {
      case 'Home': next = regions[0]; break;
      case 'End': next = adjacent(regions, regions.length, -1); break;
      case 'ArrowLeft': next = adjacent(regions, current.index, -1); break;
      case 'ArrowRight': next = adjacent(regions, current.index, 1); break;
      case 'ArrowUp': next = current.parent ?? current; break;
      case 'ArrowDown': {
        const child = adjacent(regions, current.index, 1);
        if (child?.parent === current) next = child;
        break;
      }
      case ' ': if (!event.repeat) onSelect(item); break;
      case 'Enter':
        if (!event.repeat) {
          if (current.depth === 0) onUp();
          else if (item.isDirectory) onOpen(item);
          else onSelect(item);
        }
        break;
      case 'Backspace': if (!event.repeat) onUp(); break;
      case 'Escape': setInteraction(undefined); break;
      default: return;
    }
    event.preventDefault();
    event.stopPropagation();
    if (event.key !== 'Escape') setInteraction({ key: next?.data.item?.id ?? item.id });
  }

  const view = mode === 'sunburst' ? 'Disk sunburst' : 'Disk treemap';
  return (
    <div className="orbit-diskmap" ref={ref} role="application" tabIndex={0}
      aria-label={`${view}: ${root.name || root.path}, ${formatBytes(tree.bytes)}`} aria-describedby={helpId}
      data-clickable={!keyboard && !!active?.data.item}
      onPointerMove={point} onPointerLeave={() => { if (!keyboard) setInteraction(undefined); }}
      onPointerCancel={() => setInteraction(undefined)} onClick={click} onDoubleClick={doubleClick}
      onFocus={event => {
        if (event.currentTarget.matches(':focus-visible')) setInteraction({ key: selected?.data.item?.id ?? root.id });
      }}
      onBlur={() => { if (keyboard) setInteraction(undefined); }} onKeyDown={onKeyDown}>
      <canvas key={`${root.path}:${root.id}:${mode}`} ref={base} aria-hidden="true" className="orbit-diskmap-base" />
      <canvas ref={overlay} aria-hidden="true" />
      {info && active && (
        <div className="orbit-diskmap-card" data-position={position} aria-hidden="true">
          <div className="orbit-diskmap-kind">
            {active.depth > 0 && <i style={{ backgroundColor: color(active) }} />}
            <span>{info.kind}</span>
          </div>
          <div className="orbit-diskmap-name" dir="auto">{info.name}</div>
          <div className="orbit-diskmap-size">{info.size}</div>
          <div>{info.detail}</div>
        </div>
      )}
      <span className="orbit-diskmap-sr" id={helpId}>
        Left and right move between items. Up and down move to a parent or child.
        Space selects. Enter opens a folder. Backspace goes up.
      </span>
      <span className="orbit-diskmap-sr" role="status" aria-atomic="true">
        {keyboard && info ? `${info.kind}, ${info.name}, ${info.size}, ${info.detail}` : ''}
      </span>
    </div>
  );
}
