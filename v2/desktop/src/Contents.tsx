import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { useVirtualizer } from '@tanstack/react-virtual';
import { ChevronDown, ChevronLeft, ChevronRight, ChevronUp, Search, SlidersHorizontal, X } from 'lucide-react';
import { api, type Item, type Search as SearchOptions, type Summary } from './api';
import { bytes, date, ItemIcon, kind, message, number } from './presentation';

// Leave one slot for looking ahead. A full page alone does not imply a next page.
const pageSize = 250;
const rowHeight = 29;
const filters: Record<string, () => SearchOptions> = {
  'All items': () => ({}),
  'Folders': () => ({ foldersOnly: true }),
  'Files': () => ({ filesOnly: true }),
  '1 GiB or larger': () => ({ minBytes: 1024 ** 3 }),
  'Stale folders · 180 days': () => ({ foldersOnly: true, beforeUtc: Math.floor(Date.now() / 1000) - 180 * 86400 }),
};
const columns = [
  ['name', 'Name'], ['bytes', 'Size'], ['kind', 'Kind'], ['files', 'Files'], ['modifiedUtc', 'Modified'],
] as const;
type Column = typeof columns[number][0];
const defaults = { text: '', entire: false, filter: 'All items', offset: 0 };
type Query = typeof defaults;
const orderBySize = { by: 'bytes' as Column, ascending: false };
const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });
const noItems: Item[] = [];

type Props = {
  summary: Summary;
  parent: string;
  colors: Map<string, string>;
  selectedId?: string;
  onSelect: (item: Item) => void;
  onOpen: (item: Item) => void;
};

export default function Contents({ summary, parent, colors, selectedId, onSelect, onOpen }: Props) {
  const [query, setQuery] = useState(defaults);
  const [result, setResult] = useState<{ query: Query; items: Item[]; error?: string }>();
  const [sort, setSort] = useState(orderBySize);
  const [retry, setRetry] = useState(0);
  const search = useRef<HTMLInputElement>(null);
  const scroll = useRef<HTMLDivElement>(null);
  const { offset, text, entire, filter } = query;
  const pending = result?.query !== query;
  const items = pending ? noItems : result.items;
  const hasNext = items.length > pageSize;
  const paged = hasNext || offset > 0;

  useEffect(() => {
    let stale = false;
    const timer = window.setTimeout(async () => {
      try {
        const hits = await api.search(summary.volume, {
          ...filters[filter](), query: text.trim(), parent: entire ? undefined : parent,
          limit: pageSize + 1, offset,
        });
        if (!stale) setResult({ query, items: hits });
      } catch (error) {
        if (!stale) setResult({ query, error: message(error), items: [] });
      }
    }, text ? 220 : 0);
    return () => { stale = true; clearTimeout(timer); };
  }, [summary, query, filter, text, entire, offset, parent, retry]);

  const reset = useCallback(() => { setQuery(defaults); setSort(orderBySize); }, []);
  function change(values: Partial<Query>) {
    setQuery({ ...query, offset: 0, ...values });
    setSort(orderBySize);
  }

  useEffect(() => {
    function key(e: globalThis.KeyboardEvent) {
      if (document.querySelector('dialog[open], [aria-modal="true"]')) return;
      if (e.ctrlKey && e.key.toLowerCase() === 'f') {
        e.preventDefault();
        search.current?.focus();
        search.current?.select();
      } else if (e.key === 'Escape' && !e.defaultPrevented) reset();
    }
    window.addEventListener('keydown', key);
    return () => window.removeEventListener('keydown', key);
  }, [reset]);

  const rows = useMemo(() => {
    const page = items.slice(0, pageSize);
    if (sort === orderBySize) return page;
    const { by, ascending } = sort;
    return page.sort((a, b) => (ascending ? 1 : -1) * (
      by === 'name' ? collator.compare(a.name, b.name) : by === 'kind' ? collator.compare(kind(a), kind(b)) : a[by] - b[by]
    ));
  }, [items, sort]);
  const virtual = useVirtualizer({
    count: rows.length, getScrollElement: () => scroll.current,
    estimateSize: () => rowHeight, overscan: 8,
  });
  const index = rows.findIndex(row => row.id === selectedId);
  const applied = useRef<Query>(defaults);
  useEffect(() => {
    if (!pending && applied.current !== query) {
      applied.current = query;
      if (index < 0 && rows.length) onSelect(rows[0]);
    }
  }, [pending, query, index, rows, onSelect]);
  useEffect(() => { scroll.current?.scrollTo(0, 0); }, [query, sort]);
  useEffect(() => {
    if (index >= 0) virtual.scrollToIndex(index, { align: 'auto' });
  }, [index, selectedId, virtual]);

  function listKey(e: KeyboardEvent) {
    if (rows.length === 0) return;
    let next = index;
    const step = Math.max(1, Math.floor((scroll.current?.clientHeight ?? 0) / rowHeight));
    switch (e.key) {
      case 'ArrowUp': next--; break;
      case 'ArrowDown': next++; break;
      case 'Home': next = 0; break;
      case 'End': next = rows.length - 1; break;
      case 'PageUp': next -= step; break;
      case 'PageDown': next += step; break;
      case 'Enter': if (index !== -1) onOpen(rows[index]); return;
      default: return;
    }
    e.preventDefault();
    onSelect(rows[Math.max(0, Math.min(rows.length - 1, next))]);
  }

  return <section className="contents" aria-label="Indexed contents">
    <div className="search-bar">
      <label className="scope native-select">
        <Search size={14} />{entire ? 'Entire scan' : 'Current folder'}<ChevronDown size={13} />
        <select aria-label="Search scope" value={entire ? 'all' : 'here'} onChange={e => {
          change({ entire: e.target.value === 'all' }); search.current?.focus();
        }}>
          <option value="here">Current folder</option><option value="all">Entire scan</option>
        </select>
      </label>
      <input type="search" ref={search} value={text} spellCheck={false} autoComplete="off" aria-label="Search indexed names"
        placeholder={entire ? 'Search all indexed names' : 'Search this folder'} onChange={e => change({ text: e.target.value })}
        onKeyDown={e => {
          if (e.key === 'ArrowDown' && rows.length) { e.preventDefault(); scroll.current?.focus(); onSelect(rows[0]); }
          if (e.key === 'Enter' && rows.length && !e.nativeEvent.isComposing) onOpen(rows[Math.max(0, index)]);
        }} />
      {text && <button className="icon-button clear" title="Clear search" onClick={() => { change({ text: '' }); search.current?.focus(); }}><X /></button>}
      <label className={`filters native-select${filter === defaults.filter ? '' : ' applied'}`}>
        <SlidersHorizontal size={13} /><span className="truncate">{filter === defaults.filter ? 'Filters' : filter}</span><ChevronDown size={12} />
        <select aria-label="Filters" value={filter} onChange={e => change({ filter: e.target.value })}>
          {Object.keys(filters).map(key => <option key={key}>{key}</option>)}
        </select>
      </label>
    </div>
    <div className="list-heading file-grid">
      {columns.map(([key, label]) => <button key={key} data-col={key} title={`Sort ${paged ? 'this page ' : ''}by ${label}`}
        aria-pressed={sort.by === key} onClick={() => setSort({ by: key, ascending: sort.by === key ? !sort.ascending : key === 'kind' || key === 'name' })}>
        {label}{sort.by === key && (sort.ascending ? <ChevronUp size={13} /> : <ChevronDown size={13} />)}
      </button>)}
    </div>
    <div ref={scroll} className="file-list" tabIndex={0} role="listbox" aria-label="Files and folders" aria-busy={pending}
      onKeyDown={listKey} aria-activedescendant={index >= 0 ? `orbit-row-${index}` : undefined}>
      <div style={{ height: virtual.getTotalSize(), position: 'relative' }}>
        {virtual.getVirtualItems().map(({ index: i, start }) => {
          const item = rows[i];
          return <div key={item.id} id={`orbit-row-${i}`} role="option" aria-selected={index === i} title={item.path}
            aria-posinset={i + 1} aria-setsize={rows.length} className={`file-grid file-row${i % 2 ? ' alt' : ''}`}
            style={{ height: rowHeight, transform: `translateY(${start}px)` }} onClick={() => onSelect(item)} onDoubleClick={() => onOpen(item)}>
            <span className="file-name"><ItemIcon item={item} color={colors.get(item.id)} /><span className="truncate">{item.name}</span></span>
            <span>{bytes(item.bytes)}</span><span data-col="kind">{kind(item)}</span>
            <span data-col="files">{item.isDirectory ? number(item.files) : '—'}</span><span data-col="modifiedUtc">{date(item.modifiedUtc)}</span>
          </div>;
        })}
      </div>
      {!rows.length && <div className="list-message" role="status">
        {pending ? 'Searching index…' : result.error ? <>{result.error}<button onClick={() => setRetry(retry + 1)}>Retry</button></> :
          text || offset || filter !== defaults.filter ? <>No matches<button onClick={reset}>Clear filters</button></> : 'No indexed items'}
      </div>}
    </div>
    <footer className="list-footer">
      <span className="truncate">{pending ? 'Loading…' : paged ? `Items ${number(offset + (rows.length ? 1 : 0))}–${number(offset + rows.length)}${sort === orderBySize ? ' by size' : ' · Sorted within this page'}` :
        `${number(rows.length)} ${rows.length === 1 ? 'item' : 'items'}${rows.some(item => item.isDirectory) ? '  ·  Double-click a folder to explore' : ''}`}</span>
      {paged && <div className="paging">
        <button title="Previous page" disabled={pending || !offset} onClick={() => change({ offset: offset - pageSize })}><ChevronLeft size={15} />Previous</button>
        <button title="Next page" disabled={pending || !hasNext} onClick={() => change({ offset: offset + pageSize })}>Next<ChevronRight size={15} /></button>
      </div>}
    </footer>
  </section>;
}
