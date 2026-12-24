import {
  AppWindow, Bookmark, CircleArrowDown, FileText, Folder, HardDrive, House, Image, LockKeyhole,
  Monitor, Music, Orbit, RefreshCw, Video, X, type LucideIcon,
} from 'lucide-react';
import type { Item } from './api';
import type { Catalog } from './useCatalog';
import { bytes, Dialog, ItemIcon, number, title } from './presentation';

const locationIcons: Record<string, LucideIcon> = {
  home: House, desktop: Monitor, documents: FileText, downloads: CircleArrowDown,
  pictures: Image, music: Music, videos: Video, applications: AppWindow, 'program files': AppWindow,
};

export type Saved = { volume: string; item: Item };

type Props = {
  catalog: Catalog;
  volume: string;
  count: number;
  onChoose: (volume: string) => void;
  onReview: () => void;
  onRefresh: () => void;
};

export default function Sidebar({ catalog: { drives, folders, scans }, volume, count, onChoose, onReview, onRefresh }: Props) {
  const seen = new Set([...drives.map(d => d.volume), ...folders.map(f => f.path)]);
  const recent = scans.filter(s => !seen.has(s.volume)).sort((a, b) => b.scanned - a.scanned);
  function location(path: string, Icon: LucideIcon, label: string, detail: string) {
    return <button key={path} className="location" aria-current={volume === path} title={path} onClick={() => onChoose(path)}>
      <Icon size={18} strokeWidth={1.9} />
      <span><b className="truncate">{label}</b><small className="truncate">{detail}</small></span>
    </button>;
  }
  return <aside className="sidebar" aria-label="Locations">
    <header className="brand"><Orbit size={26} strokeWidth={2.1} />Orbit
      <span title="Orbit never moves, modifies or deletes your files."><LockKeyhole size={11} />Read only</span>
    </header>
    <nav aria-label="Drives and folders">
      <h3 className="section-title">Drives<button className="icon-button" title="Refresh locations" onClick={onRefresh}><RefreshCw /></button></h3>
      {drives.map(drive => location(drive.volume, HardDrive, title(drive.volume, drive), `${bytes(drive.free, true)} free of ${bytes(drive.total, true)}`))}
      {!drives.length && <p className="no-drives">No drives found</p>}
      {folders.length > 0 && <h3 className="section-title">Smart locations</h3>}
      {folders.map(folder => location(folder.path, locationIcons[folder.name.toLowerCase()] ?? Folder, folder.name, folder.path))}
      {recent.length > 0 && <h3 className="section-title">Recent scans</h3>}
      {recent.map(scan => location(scan.volume, Folder, title(scan.volume), scan.volume))}
      {volume && !seen.has(volume) && !recent.some(s => s.volume === volume) && <>
        <h3 className="section-title">Selected location</h3>{location(volume, Folder, title(volume), volume)}
      </>}
    </nav>
    <footer>
      <button className="location review-link" onClick={onReview}>
        <Bookmark size={18} fill={count ? 'currentColor' : 'none'} />
        <span><b>Review list</b><small>{count ? `${number(count)} saved this session` : 'No items saved'}</small></span>
      </button>
    </footer>
  </aside>;
}

export function Review({ entries, onClose, onOpen, onRemove }: {
  entries: Saved[]; onClose: () => void; onOpen: (saved: Saved) => void; onRemove: (saved: Saved) => void;
}) {
  return <Dialog title="Review list" onClose={onClose}>
    <p>Saved for this session. Removing an entry leaves your files untouched.</p>
    {entries.length ? <div className="review-list">
      {entries.map(entry => <div key={entry.item.path}>
        <button onClick={() => onOpen(entry)} title={entry.item.path}>
          <ItemIcon item={entry.item} size={18} />
          <span className="truncate">{entry.item.path}</span><span>{bytes(entry.item.bytes)}</span>
        </button>
        <button className="icon-button" title="Remove from review list" onClick={() => onRemove(entry)}><X /></button>
      </div>)}
    </div> : <div className="review-empty"><Bookmark size={26} /><h3>No saved items</h3><p>Select a file or folder and choose Add to review list.</p></div>}
  </Dialog>;
}
