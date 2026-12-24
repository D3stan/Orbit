import { FolderOpen, FolderPlus, HardDrive, ShieldCheck } from 'lucide-react';
import type { Drive } from './api';
import { bytes, percent, title } from './presentation';

type Props = {
  volume: string;
  drive?: Drive;
  drives: Drive[];
  disabled: boolean;
  onPick: () => void;
  onChoose: (volume: string) => void;
  onScan: () => void;
};

function Capacity({ drive }: { drive: Drive }) {
  const used = Math.max(0, drive.total - drive.free);
  const ratio = Math.min(1, used / drive.total);
  const angle = 2 * Math.PI * ratio;
  return <div className="capacity">
    <div className="gauge" role="img" aria-label={`${percent(used, drive.total)} of ${bytes(drive.total)} used`}>
      <svg viewBox="0 0 260 260" aria-hidden="true">
        <defs>
          <linearGradient id="orbit-capacity" x1="0" y1="0" x2="1" y2="1">
            <stop offset="0%" stopColor="#8bcaff"/><stop offset="48%" stopColor="#4d96ff"/><stop offset="100%" stopColor="#356ee5"/>
          </linearGradient>
        </defs>
        <circle cx="130" cy="130" r="120" fill="none" stroke="#474a52" pathLength="180" strokeWidth="6" strokeDasharray=".18 .82" />
        <g transform="rotate(-90 130 130)" fill="none" strokeWidth="28">
          <circle cx="130" cy="130" r="96" stroke="#363a43" />
          <circle cx="130" cy="130" r="96" stroke="url(#orbit-capacity)" pathLength="1" strokeDasharray={`${ratio} 1`} />
          {ratio > 0 && ratio < 1 && <path d="M 212,130 H 240" stroke="var(--canvas)" strokeWidth="3" />}
        </g>
        <circle cx="130" cy="130" r="76" fill="none" stroke="#ffffff10" />
        {ratio > 0 && ratio < 1 && <circle cx={130 + 96 * Math.sin(angle)} cy={130 - 96 * Math.cos(angle)} r="5" fill="white" stroke="#4283ed" strokeWidth="2.5" />}
      </svg>
      <div className="gauge-label"><HardDrive /><strong>{percent(used, drive.total)}</strong><span>Used</span></div>
    </div>
    <dl className="legend">
      <div><dt><i />Used space</dt><dd>{bytes(used)}</dd></div>
      <div><dt><i />Free space</dt><dd>{bytes(drive.free)}</dd></div>
      <div><dt>Capacity</dt><dd>{bytes(drive.total)}</dd></div>
    </dl>
  </div>;
}

export default function Overview({ volume, drive, drives, disabled, onPick, onChoose, onScan }: Props) {
  return <div className="overview">
    <div className="overview-main">
      {drive && drive.total > 0 ? <Capacity drive={drive} /> : <div className="folder-overview">
        <div><FolderOpen size={46} strokeWidth={1.4} /></div>
        <h2>{volume ? 'Ready to scan' : 'Choose a folder'}</h2>
        <p>{volume ? 'See which files and folders take up the most space.' : 'Select a local folder to explore its contents.'}</p>
      </div>}
      <button className="action primary overview-action" disabled={disabled} onClick={volume ? onScan : onPick}>
        {volume ? <ShieldCheck size={16} /> : <FolderPlus size={16} />}
        {drive ? 'Standard scan' : volume ? 'Scan folder' : 'Choose folder…'}
      </button>
      <span className="muted">{volume ? 'Uses your current Windows permissions' : 'No administrator access required'}</span>
    </div>
    <section className="storage">
      <header><h2>Drives</h2><button className="action" onClick={onPick} disabled={disabled}><FolderPlus size={15} />Choose folder…</button></header>
      {drives.length ? <>
        <div className="drive-grid drive-labels"><span>Name</span><span>Usage</span><span>Free</span><span>Capacity</span></div>
        <div className="drive-rows">
          {drives.map(d => <button className="drive-grid" key={d.volume} aria-current={volume === d.volume} onClick={() => onChoose(d.volume)}>
            <span><HardDrive size={16} /><span className="truncate">{title(d.volume, d)}</span></span>
            <span><meter aria-label="Used space" min={0} max={d.total || 1} value={d.total - d.free} />{percent(d.total - d.free, d.total)}</span>
            <span>{bytes(d.free)}</span><span>{bytes(d.total)}</span>
          </button>)}
        </div>
      </> : <div className="list-message">No local drives available</div>}
    </section>
  </div>;
}
