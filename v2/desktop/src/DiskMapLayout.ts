import { hierarchy, partition, treemap, treemapSquarify, type HierarchyRectangularNode } from 'd3-hierarchy';
import type { Item, MapMode } from './api';

export const TAU = Math.PI * 2;

export interface Branch {
  item: Item | null; // null is a visual group, never an ID sent to the host
  bytes: number;
  rank: number;
  children: Branch[];
}

function branch(item: Item): Branch {
  return { item, bytes: Number.isFinite(item.bytes) ? Math.max(0, item.bytes) : 0, rank: 0, children: [] };
}

export function buildTree(root: Item, items: Item[]): Branch {
  const tree = branch(root);
  const byId = new Map([[root.id, tree]]);
  for (const item of items) {
    if (!byId.has(item.id)) byId.set(item.id, branch(item));
  }
  for (const node of byId.values()) {
    if (node === tree || !node.item) continue;
    const parent = byId.get(node.item.parentId);
    if (parent?.item?.isDirectory) parent.children.push(node);
  }

  // Folder measurements already include their descendants. If the snapshot
  // changed, allow enough space for the children we actually received.
  hierarchy(tree).eachAfter(({ data }) => {
    data.children = data.children.filter(child => child.bytes > 0).sort((a, b) => b.bytes - a.bytes);
    let known = 0;
    data.children.forEach((child, index) => {
      child.rank = index;
      known += child.bytes;
    });
    data.bytes = Math.max(data.bytes, known);
  });
  return tree;
}

function visibleTree(root: Branch, minimum: number) {
  return hierarchy(root, node => {
    // A folder at the query depth limit is a single leaf, not a new ring.
    if (node !== root && !node.children.length) return null;
    const visible: Branch[] = [];
    let known = 0;
    for (const child of node.children) {
      if (child.bytes < minimum) break;
      visible.push(child);
      known += child.bytes;
    }
    // Merge subpixel entries with the query's unreported tail. Include this
    // weight in the size ordering for squarify, preserving real color ranks.
    const remaining = node.bytes - known;
    if (remaining > 0) {
      visible.push({ item: null, bytes: remaining, rank: 0, children: [] });
      visible.sort((a, b) => b.bytes - a.bytes);
    }
    return visible;
  }).sum(node => node !== root && !node.children.length ? node.bytes : 0);
}

interface Arc {
  kind: 'arc';
  start: number;
  end: number;
  inner: number;
  outer: number;
  gap: number;
}

interface Tile {
  kind: 'tile';
  x: number;
  y: number;
  width: number;
  height: number;
  corner: number;
}

export interface Region {
  data: Branch;
  shape: Arc | Tile;
  depth: number;
  family: number;
  parent: Region | null;
  index: number;
  nested: boolean;
}

export interface Layout {
  width: number;
  height: number;
  regions: Region[];
  byId: Map<string, Region>;
}

type Node = HierarchyRectangularNode<Branch>;

export function layoutMap(root: Branch, mode: MapMode, width: number, height: number): Layout {
  const regions: Region[] = [];
  const byId = new Map<string, Region>();
  const layout = { width, height, regions, byId };
  if (Math.min(width, height) < 16) return layout;

  const radius = Math.min(width, height) * 0.466;
  const margin = Math.min(13, radius * 0.075);
  const radial = mode === 'sunburst';
  const minimum = radial ? 3 / (TAU * radius) : 40 / ((width - 2 * margin) * (height - 2 * margin));
  const tree = visibleTree(root, root.bytes * minimum);
  const levels = Math.max(1, Math.min(tree.height, 8, Math.floor(radius / 20)));
  const hole = Math.min(radius * 0.51, Math.max(43, radius * (levels < 3 ? 0.39 : 0.265)));
  const step = (radius - hole) / levels;
  const gap = Math.min(step * 0.12, Math.max(1.5, Math.min(2.5, radius * 0.011)));
  const chart = radial
    ? partition<Branch>().size([TAU, 1])(tree)
    : treemap<Branch>().size([width, height]).tile(treemapSquarify.ratio(1.15))
      .paddingOuter(node => node.depth ? 3.25 : margin)
      .paddingTop(node => node.depth ? 22 : margin)(tree);

  function visit(node: Node, parent: Region | null) {
    const { x0, x1, y0, y1, depth, data } = node;
    // Apply gutters after squarification. A fixed inner padding can consume
    // an entire narrow strip next to a disproportionately large sibling.
    const inset = !depth || radial ? 0 : Math.min(depth === 1 ? 1.25 : 0.7, (x1 - x0) * 0.15, (y1 - y0) * 0.15);
    const w = x1 - x0 - 2 * inset, h = y1 - y0 - 2 * inset;
    if (!radial && (w <= 0 || h <= 0)) return;
    const shape: Arc | Tile = radial ? {
      kind: 'arc', start: x0, end: x1,
      inner: depth ? hole + (depth - 1) * step : 0,
      outer: hole + depth * step, gap: depth ? gap : 0,
    } : {
      kind: 'tile', x: x0 + inset, y: y0 + inset, width: w, height: h, corner: Math.min(4, w * 0.16, h * 0.16),
    };
    const nested = !!node.children && (radial ? depth < levels : !depth || (depth < 8 && w >= 52 && h >= 48));
    const region = {
      data, shape, depth, family: depth <= 1 ? data.rank : parent!.family,
      parent, index: regions.length, nested,
    };
    regions.push(region);
    if (data.item) byId.set(data.item.id, region);
    if (nested) node.children?.forEach(child => visit(child, region));
  }

  visit(chart, null);
  return layout;
}

export function hitTest({ width, height, regions }: Layout, x: number, y: number): Region | undefined {
  if (regions[0]?.shape.kind === 'arc') {
    const dx = x - width / 2, dy = y - height / 2;
    const radius = Math.hypot(dx, dy);
    const angle = (Math.atan2(dx, -dy) + TAU) % TAU;
    // Divide narrow seams at their midpoint to keep the readout stable.
    for (const region of regions) {
      const s = region.shape;
      if (s.kind === 'arc' && radius >= s.inner && radius <= s.outer && angle >= s.start && angle < s.end) {
        return region;
      }
    }
  } else {
    // Children paint over parents. The root's outer gutter is never an Up target.
    for (let i = regions.length - 1; i > 0; i--) {
      const s = regions[i].shape;
      if (s.kind !== 'tile' || x < s.x || y < s.y || x > s.x + s.width || y > s.y + s.height) continue;
      const dx = Math.max(0, s.x + s.corner - x, x - (s.x + s.width - s.corner));
      const dy = Math.max(0, s.y + s.corner - y, y - (s.y + s.height - s.corner));
      if (dx * dx + dy * dy <= s.corner * s.corner) return regions[i];
    }
  }
}
