import { useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent } from 'react';
import { createPortal } from 'react-dom';
import {
  ArrowDown, ArrowRight, ArrowUp, CalendarDays, ChevronDown, CircleAlert, Folder,
  HardDrive, History, Info, LoaderCircle, Search, SearchX, X,
} from 'lucide-react';
import { api, type Change, type Comparison } from './api';
import './Compare.css';

const intervals = [1, 7, 30];
const directions = ['All changes', 'Grew', 'Shrank'] as const;
const sizes = [0, 2 ** 20, 10 * 2 ** 20, 100 * 2 ** 20, 2 ** 30];
const dateFormat = new Intl.DateTimeFormat(undefined, {
  month: 'short', day: 'numeric', year: 'numeric', timeZone: 'UTC',
});
const numberFormat = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });
const dateLabel = (day: number) => dateFormat.format(day * 86_400_000);
const trimPath = (path: string) => path.replace(/[\\/]+$/, '');
const normalize = (path: string) => trimPath(path).replaceAll('/', '\\').toLowerCase();
const displayPath = (path: string) => /^[a-z]:$/i.test(path) ? `${path}\\` : path;
const direction = (delta: number) => delta > 0 ? 'grew' : delta < 0 ? 'shrank' : undefined;

function size(bytes: number, signed = false) {
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB', 'EiB'];
  let value = Math.abs(bytes);
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  const sign = signed && bytes ? (bytes > 0 ? '+' : '−') : '';
  return `${sign}${numberFormat.format(value)} ${units[unit]}`;
}

type SortKey = 'path' | 'previous' | 'current' | 'delta';
const columns: Record<SortKey, string> = {
  path: 'Folder', previous: 'Previous', current: 'Current', delta: 'Net change',
};

function ChangeRow({ change, root, largest }: { change: Change; root: boolean; largest: number }) {
  const { path, previous, current, delta } = change;
  const clean = trimPath(path);
  const split = Math.max(clean.lastIndexOf('\\'), clean.lastIndexOf('/'));
  const name = root ? displayPath(clean) : clean.slice(split + 1);
  const parent = root ? 'Scan root' : displayPath(clean.substring(0, split));
  const recorded = (bytes: number) => !root && bytes === 0
    ? <span className="cmp-missing" title="No recorded size" aria-label="No recorded size">—</span>
    : size(bytes);

  return (
    <tr data-change={direction(delta)}>
      <th scope="row" title={path}>
        <div className="cmp-folder">
          {root ? <HardDrive size={18} /> : <Folder size={18} />}
          <div><b>{name}</b><span>{parent}</span></div>
        </div>
      </th>
      <td>{recorded(previous)}</td>
      <td>{recorded(current)}</td>
      <td className="cmp-bars" aria-hidden="true">
        <div><span style={{ width: `${50 * Math.abs(delta) / largest}%` }} /></div>
      </td>
      <td className="cmp-delta">{size(delta, true)}</td>
    </tr>
  );
}

function Changes({ history, volume }: { history: Comparison; volume: string }) {
  const { changes, baselineDay, currentDay } = history;
  const group = useId();
  const search = useRef<HTMLInputElement>(null);
  const scroll = useRef<HTMLDivElement>(null);
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState<typeof directions[number]>('All changes');
  const [minimum, setMinimum] = useState(0);
  const [sort, setSort] = useState<{ key: SortKey; ascending: boolean }>();
  const root = normalize(volume);
  // A parent already includes its children. Only the scan root can give a total.
  const overall = changes.find(row => normalize(row.path) === root);
  const largest = changes.reduce((max, row) => Math.max(max, Math.abs(row.delta)), 1);
  const text = query.trim().replaceAll('/', '\\').toLowerCase();
  const rows = changes.filter(row =>
    (filter === 'All changes' || (filter === 'Grew' ? row.delta > 0 : row.delta < 0)) &&
    Math.abs(row.delta) >= minimum && (!text || normalize(row.path).includes(text)));
  if (sort) {
    const { key, ascending } = sort;
    rows.sort((a, b) => (ascending ? 1 : -1) * (key === 'path'
      ? a.path.localeCompare(b.path, undefined, { numeric: true, sensitivity: 'base' })
      : a[key] - b[key]));
  }

  useLayoutEffect(() => {
    if (scroll.current) scroll.current.scrollTop = 0;
  }, [query, filter, minimum, sort, history]);

  function heading(key: SortKey) {
    const active = sort?.key === key;
    return (
      <th scope="col" aria-sort={active ? (sort.ascending ? 'ascending' : 'descending') : undefined}>
        <button type="button" onClick={() => setSort({ key, ascending: active ? !sort.ascending : key === 'path' })}>
          {columns[key]}
          {active && (sort.ascending ? <ArrowUp size={12} /> : <ArrowDown size={12} />)}
        </button>
      </th>
    );
  }

  return <>
    <div className="cmp-summary">
      <div title="Orbit uses the scan closest to the requested date.">
        <CalendarDays size={16} /> {dateLabel(baselineDay)} <ArrowRight size={14} /> {dateLabel(currentDay)}
        <span>UTC</span>
      </div>
      {overall && <div data-change={direction(overall.delta)}>
        <span>Overall change</span> <b className="cmp-delta">{size(overall.delta, true)}</b>
      </div>}
    </div>
    {!changes.length ? (
      <div className="cmp-message" role="status">
        <History size={32} /><h3>No size changes</h3>
        <p>Recorded folder sizes were the same on both scan days.</p>
      </div>
    ) : <>
      <div className="cmp-tools">
        <div className="cmp-segments" role="radiogroup" aria-label="Change direction">
          {directions.map(value => <label key={value}>
            <input type="radio" name={group} checked={filter === value} onChange={() => setFilter(value)} />
            <span>{value}</span>
          </label>)}
        </div>
        <div className="cmp-minimum">
          <select aria-label="Minimum change in size" value={minimum} onChange={e => setMinimum(Number(e.target.value))}>
            {sizes.map(bytes => <option key={bytes} value={bytes}>{bytes ? `≥ ${size(bytes)}` : 'Any size'}</option>)}
          </select>
          <ChevronDown size={14} />
        </div>
        <div className="cmp-search">
          <Search size={15} />
          <input ref={search} placeholder="Search changes" aria-label="Search changes by path" aria-keyshortcuts="Control+f"
            spellCheck={false} value={query} onChange={e => setQuery(e.target.value)} />
          {query ? <button type="button" aria-label="Clear search" onClick={() => {
            setQuery(''); search.current?.focus();
          }}><X size={14} /></button> : <kbd>Ctrl F</kbd>}
        </div>
      </div>
      {rows.length ? (
        <div className="cmp-scroll" ref={scroll} tabIndex={0} role="region" aria-label="Folder changes">
          <table aria-label="Recorded folder sizes">
            <colgroup><col /><col className="cmp-size" /><col className="cmp-size" />
              <col className="cmp-bars" /><col className="cmp-net" /></colgroup>
            <thead><tr>
              {heading('path')}{heading('previous')}{heading('current')}
              <th className="cmp-bars" aria-hidden="true"><span>Shrank</span><span>Grew</span></th>
              {heading('delta')}
            </tr></thead>
            <tbody>{rows.map(row => <ChangeRow key={`${row.path}:${row.delta}`} change={row}
              root={normalize(row.path) === root} largest={largest} />)}</tbody>
          </table>
        </div>
      ) : (
        <div className="cmp-message">
          <SearchX size={32} /><h3>No matching changes</h3>
          <button className="cmp-action" type="button" onClick={() => {
            setQuery(''); setFilter('All changes'); setMinimum(0); search.current?.focus();
          }}>Clear filters</button>
        </div>
      )}
      <footer className="cmp-footer">
        <strong role="status">{rows.length} of {changes.length} changes shown</strong>
        <span><Info size={14} />History includes the root and folders ≥ 1 MiB. A dash means no size was recorded.</span>
      </footer>
    </>}
  </>;
}

type Result = { history: Comparison } | { error: string };

export default function Compare({ volume, onClose }: { volume: string; onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const title = useId();
  const intervalGroup = useId();
  const [days, setDays] = useState(7);
  const [attempt, setAttempt] = useState(0);
  const [result, setResult] = useState<Result>();

  useLayoutEffect(() => {
    const modal = dialog.current!;
    const opener = document.activeElement;
    modal.showModal();
    modal.querySelector<HTMLInputElement>('input:checked')?.focus();
    return () => {
      modal.close();
      if (opener instanceof HTMLElement) opener.focus({ preventScroll: true });
    };
  }, []);

  useEffect(() => {
    let active = true;
    setResult(undefined);
    api.growth(volume, days).then(history => {
      if (active) setResult({ history });
    }, error => {
      if (active) setResult({ error: error instanceof Error ? error.message : String(error) });
    });
    return () => { active = false; };
  }, [volume, days, attempt]);

  function onKeyDown(event: KeyboardEvent<HTMLDialogElement>) {
    event.stopPropagation();
    if (event.key === 'Escape' && !event.nativeEvent.isComposing) {
      event.preventDefault();
      onClose();
    } else if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'f') {
      event.preventDefault();
      const input = dialog.current?.querySelector<HTMLInputElement>('.cmp-search input');
      input?.focus();
      input?.select();
    }
  }

  function content() {
    if (!result) return <div className="cmp-message" role="status">
      <LoaderCircle className="cmp-loader" size={26} /><h3>Reading scan history…</h3>
    </div>;
    if ('error' in result) return <div className="cmp-message" role="alert">
      <CircleAlert size={32} /><h3>Couldn’t read scan history</h3><p>{result.error}</p>
      <button type="button" className="cmp-action" onClick={() => {
        dialog.current?.querySelector<HTMLInputElement>('input:checked')?.focus();
        setAttempt(attempt + 1);
      }}>Try again</button>
    </div>;
    const { currentDay, baselineDay } = result.history;
    if (currentDay <= 0) return <div className="cmp-message" role="status">
      <History size={32} /><h3>No scan history yet</h3>
      <p>Scan this location on two different UTC days to compare folder sizes.</p>
    </div>;
    if (baselineDay <= 0 || baselineDay >= currentDay) return <div className="cmp-message" role="status">
      <CalendarDays size={32} /><h3>One more scan day needed</h3>
      <p>The latest scan was {dateLabel(currentDay)} UTC. Scan this location again on a later UTC day to compare folder sizes.</p>
    </div>;
    return <Changes history={result.history} volume={volume} />;
  }

  return createPortal(
    <dialog className="orbit-compare" ref={dialog} aria-labelledby={title} onKeyDown={onKeyDown}
      onCancel={event => { event.preventDefault(); onClose(); }}
      onClick={event => { event.stopPropagation(); if (event.target === event.currentTarget) onClose(); }}>
      <div className="cmp-panel">
        <header className="cmp-header">
          <History size={22} />
          <div className="cmp-title">
            <h2 id={title}>Storage changes</h2><div title={volume}>{displayPath(volume)}</div>
          </div>
          <span>Look back</span>
          <div className="cmp-segments" role="radiogroup" aria-label="Look back" title="Compare with the nearest available scan">
            {intervals.map(value => <label key={value}>
              <input type="radio" name={intervalGroup} checked={days === value} onChange={() => setDays(value)} />
              <span>{value === 1 ? '1 day' : `${value} days`}</span>
            </label>)}
          </div>
          <button type="button" className="cmp-close" onClick={onClose} aria-label="Close comparison" title="Close (Esc)">
            <X size={18} />
          </button>
        </header>
        {content()}
      </div>
    </dialog>, document.body,
  );
}
