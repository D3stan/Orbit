import { useEffect, useState } from 'react';
import { api, type Item, type Summary } from './api';
import { message, palette } from './presentation';

export type Place = { volume: string; id: string; path?: string; selection?: Item };
type Folder = { place: Place; root: Item; ancestors: Item[]; items: Item[]; colors: Map<string, string> };
type Selection = { place: Place; item: Item };

// A rebuilt index can reuse a numeric ID for a different path. Check the
// original path before restoring a selection or following a history entry.
async function readFolder(place: Place): Promise<Folder> {
  const { volume, id } = place;
  const [ancestors, items] = await api.folder(volume, id);
  const root = ancestors.at(-1);
  if (!root?.isDirectory || root.id !== id || (place.path && root.path !== place.path)) {
    throw new Error('The indexed folder has changed. Open the scan root to browse the latest results.');
  }
  const colors = new Map<string, string>();
  const branches = items.filter(child => child.parentId === id).sort((a, b) => b.bytes - a.bytes);
  branches.forEach((child, i) => colors.set(child.id, palette[i % palette.length]));
  for (const child of items) {
    const inherited = colors.get(child.parentId);
    if (inherited) colors.set(child.id, inherited);
  }
  return { place, root, ancestors, items, colors };
}

export function useFolder(place: Place | undefined, summary: Summary | undefined) {
  const [loaded, setLoaded] = useState<Folder>();
  const [failure, setFailure] = useState<{ place: Place; message: string }>();
  const [selection, setSelection] = useState<Selection>();
  const [attempt, setAttempt] = useState(0);
  const folder = loaded?.place === place && summary ? loaded : undefined;
  const selected = selection?.place === place && folder ? selection?.item : undefined;

  useEffect(() => {
    if (!summary || !place) return;
    let stale = false;
    setFailure(undefined);
    readFolder(place).then(async next => {
      if (stale) return;
      // A review entry can be outside the map budget. Resolve its ID against
      // the current index before exposing Reveal or any other item action.
      const target = place.selection;
      const candidates = [next.root, ...next.items];
      let first = next.items.find(child => child.parentId === place.id) ?? next.root;
      if (target) {
        first = candidates.find(item => item.id === target.id) ?? await api.get(place.volume, target.id);
        if (stale) return;
        if (first.path !== target.path) throw new Error('The saved item has changed since it was added.');
      }
      setLoaded(next);
      setSelection(previous => {
        const saved = previous?.place === place && previous.item;
        const match = saved ? candidates.find(item => item.id === saved.id && item.path === saved.path) : undefined;
        return { place, item: match ?? first };
      });
    }).catch(error => {
      if (stale) return;
      setFailure({ place, message: message(error) });
      setLoaded(undefined);
    });
    return () => { stale = true; };
  }, [place, summary, attempt]);

  return {
    folder, selected,
    error: failure?.place === place ? failure?.message : undefined,
    retry: () => setAttempt(value => value + 1),
    select: (item: Item) => { if (place) setSelection({ place, item }); },
  };
}
