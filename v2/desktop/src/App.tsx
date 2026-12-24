import { useEffect, useRef, useState, type ReactNode } from 'react';
import {
  Activity, ArrowUp, BookOpen, ChartPie, ChevronDown, ChevronLeft, ChevronRight, CircleAlert, Columns2,
  FolderOpen, FolderPlus, LayoutDashboard, LoaderCircle, PanelLeft, PanelRight, RefreshCw,
  Settings as Gear, ShieldAlert, Square, X,
} from 'lucide-react';
import { api, type Item } from './api';
import DiskMap from './DiskMap';
import Compare from './Compare';
import Contents from './Contents';
import Inspector, { ScanButtons, ScanInfo, ScanPanel } from './Inspector';
import Overview from './Overview';
import Settings, { useDisplay } from './Settings';
import Sidebar, { Review, type Saved } from './Sidebar';
import { absolute, bytes, date, Dialog, isDrive, message, number, ROOT, title } from './presentation';
import { useCatalog, type ScanRequest } from './useCatalog';
import { useFolder, type Place } from './useFolder';
import './app.css';

function Split({ map, children, percent, setPercent }: {
  map: ReactNode; children: ReactNode; percent: number; setPercent: (value: number) => void;
}) {
  function resize(value: number) { setPercent(Math.min(77, Math.max(25, Math.round(value)))); }
  return <div className="split" style={{ gridTemplateRows: `minmax(110px, ${percent}fr) 5px minmax(142px, ${100 - percent}fr)` }}>
    <div className="map-host">{map}</div>
    <div role="separator" aria-label="Resize map" className="divider" aria-orientation="horizontal" tabIndex={0}
      aria-valuenow={percent} aria-valuemin={25} aria-valuemax={77}
      onPointerDown={e => { if (e.button === 0) e.currentTarget.setPointerCapture(e.pointerId); }}
      onPointerMove={e => {
        if (!e.currentTarget.hasPointerCapture(e.pointerId)) return;
        const rect = e.currentTarget.parentElement!.getBoundingClientRect();
        resize(100 * (e.clientY - rect.top) / rect.height);
      }}
      onDoubleClick={() => resize(56)} onKeyDown={e => {
        if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
          e.preventDefault(); resize(percent + (e.key === 'ArrowUp' ? -3 : 3));
        }
      }} />
    {children}
  </div>;
}

function ConfirmScan({ request, switching, onClose, onStart }: {
  request: ScanRequest; switching: boolean; onClose: () => void; onStart: () => void;
}) {
  const { fast, watch, volume } = request;
  return <Dialog title={watch ? `Scan and monitor ${volume}` : fast ? `Fast NTFS scan of ${volume}` : `Standard rescan of ${volume}`} onClose={onClose}>
    {fast && <>
      <h3 className="permission"><ShieldAlert size={18} />Administrator access required</h3>
      <p>This unsigned preview uses a separate reader to index names, paths, dates and sizes on {volume}, including protected folders. Approve orbit-reader.exe only if you trust the package.</p>
      <p>The index stays on this PC. MCP access requires sharing this drive and separately allowing elevated indexes.</p>
      <p>{watch ? 'The elevated reader will check for changes every minute until you stop monitoring or close Orbit.' : 'The elevated reader will close when the scan finishes.'}</p>
    </>}
    {switching && <p className="switch-warning">Switching scan methods resets the drive’s comparison history{fast ? '.' : ' and journal checkpoint. Protected folders may be skipped.'}</p>}
    <footer><button className="action" onClick={onClose}>Cancel</button>
      <button className="action primary" onClick={onStart}>{fast ? 'Continue to approval' : 'Start standard scan'}</button>
    </footer>
  </Dialog>;
}

function useNarrow(width: number) {
  const test = `(max-width: ${width}px)`;
  const [narrow, setNarrow] = useState(() => matchMedia(test).matches);
  useEffect(() => {
    const mq = matchMedia(test);
    const change = () => setNarrow(mq.matches);
    mq.addEventListener('change', change);
    return () => mq.removeEventListener('change', change);
  }, [test]);
  return narrow;
}

export default function App() {
  const { catalog, loading, notice, setNotice, active, refresh, start, stop } = useCatalog();
  const [history, setHistory] = useState<{ places: Place[]; index: number }>({ places: [], index: -1 });
  const display = useDisplay();
  const { mode, setMode, layout, update } = display;
  const [review, setReview] = useState<Saved[]>([]);
  const [modal, setModal] = useState<'review' | 'compare' | 'options' | 'settings' | 'guide' | ScanRequest>();
  const [picking, setPicking] = useState(false);
  const narrow = useNarrow(880);
  const compact = useNarrow(690);
  // Temporary drawers on small windows should never overwrite the desktop layout.
  const [drawer, setDrawer] = useState<'left' | 'right'>();
  const left = narrow ? drawer === 'left' : layout.left;
  const right = compact ? drawer === 'right' : layout.right;
  const setRight = (open: boolean) => compact ? setDrawer(open ? 'right' : undefined) : update({ right: open });
  const current = history.places[history.index];
  const volume = current?.volume ?? '';
  const summary = catalog.scans.find(scan => scan.volume === volume);
  const drive = catalog.drives.find(d => d.volume === volume);
  const { folder, selected, select, error, retry } = useFolder(current, summary);
  const root = folder?.root;
  const busy = !!active || picking;
  const label = title(volume, drive);
  const close = () => setModal(undefined);
  const saved = review.find(entry => entry.item.path === selected?.path);
  const canGoUp = !!root && root.id !== ROOT && root.parentId !== '0';

  useEffect(() => { setDrawer(undefined); }, [narrow, compact]);
  useEffect(() => {
    if (current || loading) return;
    const latest = [...catalog.scans].sort((a, b) => b.scanned - a.scanned)[0];
    const initial = latest?.volume ?? catalog.drives[0]?.volume ?? catalog.folders[0]?.path;
    if (initial) setHistory({ places: [{ volume: initial, id: ROOT }], index: 0 });
  }, [catalog, loading, current]);

  function hideDrawers() { setDrawer(undefined); }
  function navigate(target: Place) {
    hideDrawers();
    setNotice('');
    setHistory(old => {
      const here = old.places[old.index];
      const duplicate = here?.volume === target.volume && here?.id === target.id;
      const places = old.places.slice(0, old.index + (duplicate ? 0 : 1)).slice(-99);
      return { places: [...places, target], index: places.length };
    });
  }
  const choose = (path: string) => navigate({ volume: path, id: ROOT });
  function move(delta: number) {
    const index = history.index + delta;
    if (history.places[index]) {
      hideDrawers(); setNotice(''); setHistory({ ...history, index });
    }
  }
  function up() {
    if (!canGoUp) return;
    navigate({ volume, id: root.parentId, path: folder.ancestors.at(-2)?.path });
  }
  function open(item: Item) {
    if (item.isDirectory) navigate({ volume, id: item.id, path: item.path });
    else { select(item); setRight(true); }
  }
  function remove(entry: Saved) { setReview(list => list.filter(row => row !== entry)); }
  function inspect({ volume, item }: Saved) {
    close();
    navigate({ volume, id: item.id === ROOT ? ROOT : item.parentId, selection: item });
    setRight(true);
  }
  async function pick() {
    if (busy) return;
    setPicking(true);
    try {
      const path = await api.pick();
      if (path) {
        const normalized = path.replace(/[\\/]+$/, '');
        choose(normalized);
        if (!isDrive(normalized) && !catalog.scans.some(scan => scan.volume === normalized)) {
          void start({ volume: normalized, fast: false, watch: false });
        }
      }
    } catch (e) { setNotice(message(e)); }
    finally { setPicking(false); }
  }
  function request(fast = false, watch = false) {
    if (busy || !volume || (fast && (!drive?.ntfs || catalog.readerError))) return;
    const next = { volume, fast, watch };
    if (fast || summary?.journal) setModal(next);
    else { close(); void start(next); }
  }
  const options = { volume, drive, summary, busy, request, readerError: catalog.readerError };
  function rescan() {
    if (busy || !volume) return;
    if (!summary || (summary.journal && (!drive?.ntfs || catalog.readerError))) setModal('options');
    else request(summary.journal);
  }

  useEffect(() => {
    function key(e: KeyboardEvent) {
      if (modal || e.defaultPrevented) return;
      if (e.altKey && e.key === 'ArrowLeft') move(-1);
      else if (e.altKey && e.key === 'ArrowRight') move(1);
      else if (e.altKey && e.key === 'ArrowUp') up();
      else if (e.ctrlKey && e.key === ',') setModal('settings');
      else if (e.ctrlKey && e.key.toLowerCase() === 'o') void pick();
      else if (e.key === 'F5') rescan();
      else if (e.key === 'Escape' && (narrow || compact)) hideDrawers();
      else return;
      e.preventDefault();
    }
    window.addEventListener('keydown', key);
    return () => window.removeEventListener('keydown', key);
  });

  const crumbs = useRef<HTMLElement>(null);
  useEffect(() => { if (crumbs.current) crumbs.current.scrollLeft = crumbs.current.scrollWidth; }, [folder, left, right]);
  const progress = active?.progress;
  const monitoring = active?.watch && active.updated && !active.updated.estimated && (!progress || /^monitoring/i.test(progress.stage));
  const localScan = active?.volume === volume;
  const scanText = active?.stopping ? 'Stopping…' : monitoring ? `Monitoring · Updated ${date(active.updated!.scanned)}` :
    progress ? `${progress.stage}${progress.count ? ` · ${number(progress.count)} entries` : '…'}` :
    active?.fast ? 'Waiting for administrator approval…' : 'Starting scan…';
  return <div className={`orbit-shell${left ? ' has-left' : ''}${right ? ' has-right' : ''}`}>
    {((narrow && left) || (compact && right)) && <button className="scrim" aria-label="Close panel" onClick={hideDrawers} />}
    {left && <Sidebar catalog={catalog} volume={volume} onChoose={choose} count={review.length}
      onReview={() => setModal('review')} onRefresh={() => void refresh()} />}
    <header className="toolbar">
      <button className="icon-button" title="Toggle locations" aria-pressed={left} onClick={() => narrow ? setDrawer(left ? undefined : 'left') : update({ left: !left })}><PanelLeft /></button>
      <div className="tool-group">
        <button title="Back (Alt+Left)" disabled={history.index <= 0} onClick={() => move(-1)}><ChevronLeft /></button>
        <button title="Forward (Alt+Right)" disabled={history.index >= history.places.length - 1} onClick={() => move(1)}><ChevronRight /></button>
        <button title="Parent folder (Alt+Up)" disabled={!canGoUp} onClick={up}><ArrowUp /></button>
      </div>
      <div className="tool-space" />
      <div className="tool-group">
        <button title="Choose folder (Ctrl+O)" disabled={busy} onClick={pick}><FolderPlus /></button>
        {active ? <button title={active.watch ? 'Stop monitoring' : 'Stop scan'} disabled={active.stopping} onClick={stop}><Square size={14} fill="currentColor" /></button> :
          <button title="Refresh scan (F5)" disabled={!volume || picking} onClick={rescan}><RefreshCw /></button>}
        <button className="scan-menu" title="Scan options" disabled={!volume || busy} onClick={() => setModal('options')}><ChevronDown /></button>
        <button title="Compare daily scans" aria-label="Compare daily scans" disabled={!summary || summary.estimated} onClick={() => setModal('compare')}><Columns2 /></button>
      </div>
      <div className="tool-group modes">
        <button title="Sunburst" aria-label="Sunburst" disabled={!summary} aria-pressed={mode === 'sunburst'} onClick={() => setMode('sunburst')}><ChartPie /></button>
        <button title="Treemap" aria-label="Treemap" disabled={!summary} aria-pressed={mode === 'treemap'} onClick={() => setMode('treemap')}><LayoutDashboard /></button>
      </div>
      <button className="icon-button" title="Toggle inspector" aria-pressed={right} onClick={() => setRight(!right)}><PanelRight /></button>
      <button className="icon-button" title="Settings (Ctrl+,)" aria-label="Settings" aria-keyshortcuts="Control+,"
        aria-haspopup="dialog" onClick={() => setModal('settings')}><Gear /></button>
    </header>
    <main>
      <header className="location-heading">
        <div className="location-info">
          <div className="location-title">
            <h1 className="truncate" title={root?.path ?? volume}>{root && root.id !== ROOT ? root.name : label || 'Storage overview'}</h1>
            <p className="truncate" title={root?.path ?? volume}>{root?.path ?? absolute(volume)}</p>
          </div>
          {!loading && !summary && <button className="setup-link" aria-haspopup="dialog" onClick={() => setModal('guide')}>
            <BookOpen size={15} />Get started
          </button>}
        </div>
        {summary ? <>
          <div className="updated"><span>{summary.estimated ? 'Fast estimate' : summary.journal ? 'NTFS journal  ·  Last updated' : 'Last updated'}</span>{date(summary.scanned)}</div>
          <nav className="breadcrumbs" ref={crumbs} aria-label="Folder path">
            {folder?.ancestors.map((item, i) => <span key={item.id}>
              {i > 0 && <ChevronRight size={12} />}
              {i > 0 && folder.ancestors[i - 1].id !== item.parentId && <>…<ChevronRight size={12} /></>}
              <button className="truncate" title={item.path} aria-current={root?.id === item.id} onClick={() => open(item)}>
                {item.id === ROOT ? label : item.name}
              </button>
            </span>)}
          </nav>
          <dl className="stats">
            <div><dt>Scanned</dt><dd>{bytes(root?.bytes ?? summary.bytes)}</dd></div>
            <div><dt>Files</dt><dd>{number(root?.files ?? summary.files)}</dd></div>
            <div><dt>Skipped</dt><dd className={summary.skipped ? 'amber' : ''}>{number(summary.skipped)}</dd></div>
          </dl>
        </> : <div className="updated"><span>{drive?.ntfs ? 'NTFS drive' : drive ? 'Drive' : 'Folder'}</span>{localScan ? 'Scanning…' : volume ? 'Not scanned' : ''}</div>}
      </header>
      {active && <div className={`status${monitoring ? ' monitoring' : ''}`} role="status">
        {monitoring ? <Activity size={16} /> : <LoaderCircle className="spinner" size={16} />}
        <span className="truncate" title={active.volume}>{active.volume}  ·  {scanText}</span>
        <button disabled={active.stopping} onClick={stop}>{active.watch ? 'Stop monitoring' : 'Stop scan'}</button>
      </div>}
      {summary?.estimated && !localScan && <div className="status message" role="status"><CircleAlert size={15} /><span>
        Local estimate. The journal couldn’t confirm changes during this scan. Some sizes and paths may be out of date. Monitoring, history and MCP are off for this scan. Press F5 for a full refresh.
      </span></div>}
      {notice && <div className="status message" role="alert"><CircleAlert size={15} /><span>{notice}</span>
        <button title="Dismiss" onClick={() => setNotice('')}><X size={15} /></button></div>}
      {error ? <div className="center-message"><CircleAlert /><p>{error}</p><button className="action" onClick={retry}>Retry</button>
        <button className="action" onClick={() => choose(volume)}>Open scan root</button></div> :
        loading || (summary && !folder) ? <div className="center-message"><LoaderCircle className="spinner" />{summary ? 'Reading index…' : 'Loading locations…'}</div> :
        summary && folder ? <Split percent={layout.split} setPercent={split => update({ split })} map={folder.root.bytes > 0 && folder.items.length ?
          <DiskMap root={folder.root} items={folder.items} mode={mode} selectedId={selected?.id} onSelect={select} onOpen={open} onUp={up} /> :
          <div className="center-message"><FolderOpen /><h2>No measured data</h2><p>This folder is empty or its contents could not be read.</p></div>}>
          <Contents key={`${volume}|${folder.root.id}`} summary={summary} parent={folder.root.id} colors={folder.colors}
            selectedId={selected?.id} onSelect={select} onOpen={open} />
        </Split> : <Overview {...{ volume, drive }} drives={catalog.drives} disabled={busy} onChoose={choose} onPick={pick} onScan={() => request()} />}
    </main>
    {right && <aside className="inspector" aria-label={summary ? 'Inspector' : 'Scan options'}>
      {summary && folder && selected ? <Inspector item={selected} root={folder.root} items={folder.items} summary={summary} drive={drive} saved={!!saved}
        onSave={() => saved ? remove(saved) : setReview(old => [...old, { item: selected, volume }])} onOpen={open} onError={setNotice} /> :
        !summary ? <ScanPanel {...options} /> : <div className="center-message">{error ? 'Inspector unavailable' : 'Reading details…'}</div>}
    </aside>}
    {(modal === 'settings' || modal === 'guide') && <Settings guide={modal === 'guide'} display={display} scans={catalog.scans} onClose={close} />}
    {modal === 'compare' && <Compare volume={volume} onClose={close} />}
    {modal === 'review' && <Review entries={review} onClose={close} onOpen={inspect} onRemove={remove} />}
    {modal === 'options' && <Dialog title={`Scan ${label}`} onClose={close}>
      <ScanInfo {...options} /><div className="scan-choices"><ScanButtons {...options} /></div>
    </Dialog>}
    {modal && typeof modal === 'object' && <ConfirmScan request={modal} switching={!!summary && summary.journal !== modal.fast}
      onClose={close} onStart={() => { close(); void start(modal); }} />}
  </div>;
}
