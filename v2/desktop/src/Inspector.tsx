import { useEffect, useMemo, useState } from 'react';
import {
  Activity, ArrowRight, BookmarkCheck, BookmarkPlus, Check, Copy, Folder, FolderOpen, HardDrive,
  LockKeyhole, ShieldCheck, TriangleAlert, Zap,
} from 'lucide-react';
import { api, type Drive, type Item, type Summary } from './api';
import { absolute, bytes, date, isDrive, ItemIcon, kind, message, number, percent, ROOT, title } from './presentation';

export type ScanOptions = {
  volume: string;
  drive?: Drive;
  summary?: Summary;
  readerError: string | null;
  busy: boolean;
  request: (fast?: boolean, watch?: boolean) => void;
};

export function ScanButtons({ volume, drive, summary, busy, request, readerError }: ScanOptions) {
  return <>
    <button className="action primary" disabled={busy || !volume} onClick={() => request()}>
      <ShieldCheck size={16} />{isDrive(volume) ? (summary?.journal ? 'Standard rescan…' : 'Standard scan') : 'Scan folder'}
    </button>
    {drive?.ntfs && !readerError && <button className="action" disabled={busy} onClick={() => request(true)}>
      <Zap size={16} />Fast NTFS scan…
    </button>}
    {drive?.ntfs && !readerError && <button className="action" disabled={busy || summary?.estimated} onClick={() => request(true, true)}>
      <Activity size={16} />{summary ? 'Monitor changes…' : 'Scan and monitor…'}
    </button>}
  </>;
}

export function ScanInfo({ drive, volume, readerError, summary }: Pick<ScanOptions, 'drive' | 'volume' | 'readerError' | 'summary'>) {
  return <div className="method-list">
    <section>
      <h3><ShieldCheck size={15} />{isDrive(volume) ? 'Standard scan' : 'Folder scan'}</h3>
      <p>Uses your current permissions and skips inaccessible locations.</p>
    </section>
    {drive?.ntfs && <section>
      <h3><Zap size={15} />{readerError ? 'Fast scan unavailable' : 'Fast NTFS scan · Preview'}</h3>
      <p>{readerError || 'Reads the file table. Requires a readable change journal and administrator approval.'}</p>
    </section>}
    {drive?.ntfs && !readerError && <section>
      <h3><Activity size={15} />Monitoring</h3>
      <p>{summary?.estimated ? 'Refresh this estimate with a successful Fast scan before starting monitoring.' :
        'Off by default. Checks the change journal every minute until you stop monitoring or close Orbit.'}</p>
    </section>}
  </div>;
}

export function ScanPanel(props: ScanOptions) {
  const { drive, volume } = props;
  return <>
    <div className="inspector-body">
      <div className="panel-card identity">
        {isDrive(volume) ? <HardDrive size={22} /> : <Folder size={22} />}
        <div><h2 className="truncate">{title(volume, drive) || 'Choose a location'}</h2>
          <p className="truncate" title={absolute(volume)}>{absolute(volume)}{drive?.ntfs ? '  ·  NTFS' : ''}</p></div>
      </div>
      <h3 className="section-title">Scan options</h3>
      <ScanInfo {...props} />
      <div className="privacy"><LockKeyhole size={15} /><p>Orbit saves names, paths, dates and sizes locally. Your files stay untouched.</p></div>
    </div>
    {volume && <footer className="inspector-actions"><ScanButtons {...props} /></footer>}
  </>;
}

type Props = {
  item: Item;
  root: Item;
  items: Item[];
  summary: Summary;
  drive?: Drive;
  saved: boolean;
  onSave: () => void;
  onOpen: (item: Item) => void;
  onError: (message: string) => void;
};

export default function Inspector({ item, root, items, summary, drive, saved, onSave, onOpen, onError }: Props) {
  const { volume } = summary;
  const visible = useMemo(() => items.filter(child => child.parentId === item.id)
    .sort((a, b) => b.bytes - a.bytes).slice(0, 3), [items, item.id]);
  const [lookup, setLookup] = useState<{ owner: Item; children: Item[] }>();
  const children = lookup?.owner === item ? lookup.children : visible;
  const [parent, setParent] = useState<{ owner: Item; folder: Item }>();
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    let stale = false;
    setCopied(false);
    // The map can omit small branches, and whole-index results may be outside
    // the focused folder. Read direct children and the actual parent by ID.
    const timer = window.setTimeout(() => {
      if (item.isDirectory && !item.reparse && visible.length < 3) {
        api.search(volume, { parent: item.id, limit: 3 }).then(rows => {
          if (!stale) setLookup({ owner: item, children: rows.slice(0, 3) });
        }).catch(error => { if (!stale) onError(message(error)); });
      }
      if (item.id !== ROOT && item.parentId !== root.id && item.parentId !== '0') {
        api.get(volume, item.parentId).then(folder => {
          if (!stale) setParent({ owner: item, folder });
        }).catch(error => { if (!stale) onError(message(error)); });
      }
    }, 80);
    return () => { stale = true; clearTimeout(timer); };
  }, [item, root.id, summary, volume, onError, visible]);

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1500);
    return () => clearTimeout(timer);
  }, [copied]);

  const container = item.parentId === root.id ? root : parent?.owner === item ? parent.folder : undefined;
  const label = item.id === ROOT ? title(volume, drive) : item.name;
  return <>
    <div className="inspector-body" key={item.id}>
      <div className="panel-card identity">
        {item.id === ROOT && drive ? <HardDrive size={21} /> : <ItemIcon item={item} size={21} />}
        <div><h2 className="truncate" title={label}>{label}</h2><p className="truncate" title={item.path}>{item.path}</p></div>
        <button className="icon-button" title={copied ? 'Copied' : 'Copy path'} onClick={() => {
          if (!navigator.clipboard) { onError('Clipboard access is unavailable. Select the path to copy it manually.'); return; }
          navigator.clipboard.writeText(item.path).then(() => setCopied(true)).catch(error => onError(message(error)));
        }}>{copied ? <Check /> : <Copy />}</button>
      </div>
      <div className="panel-card size-card">
        <div><strong title={`${number(item.bytes)} bytes`}>{bytes(item.bytes)}</strong> Size</div>
        <div className="shares">
          {container && <span><b>{percent(item.bytes, container.bytes)}</b> of parent</span>}
          <span><b>{percent(item.bytes, summary.bytes)}</b> of scan</span>
        </div>
      </div>
      {summary.skipped > 0 && <div className="panel-card warning">
        <h3><TriangleAlert size={14} />Limited access</h3>
        <p>{number(summary.skipped)} {summary.skipped === 1 ? 'location was' : 'locations were'} skipped during this scan. Totals may be incomplete.</p>
      </div>}
      {children.length > 0 && <>
        <h3 className="section-title">Largest children</h3>
        <div className="panel-card largest">
          {children.map(child => <button key={child.id} onClick={() => onOpen(child)} title={child.path}>
            <ItemIcon item={child} /><span className="truncate">{child.name}</span><span>{bytes(child.bytes)}</span>
          </button>)}
        </div>
      </>}
      <h3 className="section-title">Details</h3>
      <dl className="panel-card details">
        <div><dt>Kind</dt><dd>{kind(item)}</dd></div>
        <div><dt>On disk</dt><dd title={`${number(item.allocated)} bytes`}>{bytes(item.allocated)}</dd></div>
        {item.isDirectory && <div><dt>Files</dt><dd>{number(item.files)}</dd></div>}
        <div><dt>Modified</dt><dd>{date(item.modifiedUtc)}</dd></div>
      </dl>
    </div>
    <footer className="inspector-actions">
      {item.isDirectory && root.id !== item.id && <button className="action" onClick={() => onOpen(item)}><ArrowRight size={16} />Open in map</button>}
      {container && container.id !== root.id && <button className="action" onClick={() => onOpen(container)}><Folder size={16} />Show parent folder</button>}
      <button className="action" onClick={() => api.reveal(volume, item).catch(error => onError(message(error)))}><FolderOpen size={16} />Reveal in Explorer</button>
      <button className="action primary" onClick={onSave}>{saved ? <BookmarkCheck size={16} /> : <BookmarkPlus size={16} />}
        {saved ? 'Remove from review list' : 'Add to review list'}</button>
    </footer>
  </>;
}
