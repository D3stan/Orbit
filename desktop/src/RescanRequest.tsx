import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { ShieldAlert } from 'lucide-react';
import { api, type Summary } from './api';
import { absolute, Dialog, isDrive } from './presentation';
import type { Catalog, ScanRequest } from './useCatalog';

type Target = Pick<Summary, 'volume' | 'scanned' | 'journal'>;
const fields = ['orbitRequest', 'volume', 'scanned', 'journal'];

function parse(text: string): Target | undefined {
  if (text.length > 200_000) return;
  let value;
  try { value = JSON.parse(text); } catch { return; }
  if (!value || typeof value !== 'object' || Array.isArray(value) || Object.keys(value).length !== fields.length ||
    !fields.every(key => Object.hasOwn(value, key))) return;
  // Reject duplicate fields and fractional timestamps that JSON.parse could silently round.
  const tokens = text.replace(/"(?:[^"\\]|\\.)*"/g, '');
  if (tokens.match(/:/g)?.length !== fields.length || /\d[.eE]/.test(tokens)) return;
  const { orbitRequest, volume, scanned, journal } = value;
  if (orbitRequest !== 'rescan' || typeof journal !== 'boolean' || !Number.isSafeInteger(scanned) ||
    scanned <= 0 || scanned > 253402300799 || typeof volume !== 'string' || volume.length > 32767 ||
    !/^[A-Z]:(?:\\[^\\/:*?"<>|]+)*$/.test(volume) || /[\p{Cc}\p{Bidi_Control}\p{Zl}\p{Zp}]/u.test(volume) ||
    volume.split('\\').some(part => part === '.' || part === '..')) return;
  return { volume, scanned, journal };
}

function match(target: Target, catalog: Catalog): Summary | string {
  const scan = catalog.scans.find(s => s.volume === target.volume);
  if (!scan) return 'This location has no saved scan in Orbit.';
  if (scan.estimated !== false) return 'Estimates are local only. Refresh the scan in Orbit first.';
  if (scan.scanned !== target.scanned || scan.journal !== target.journal) {
    return 'The scan time or method has changed. Ask your agent for a new request.';
  }
  const drive = catalog.drives.find(d => d.volume === scan.volume.slice(0, 2));
  if (!drive) return 'This drive is unavailable. Reconnect it and try again.';
  if (scan.journal && (!isDrive(scan.volume) || !drive.ntfs || catalog.readerError !== null)) {
    return 'Fast NTFS scan is unavailable. Orbit won’t switch to a Standard scan.';
  }
  return scan;
}

export function FastAccess({ volume, watch }: { volume: string; watch: boolean }) {
  return <>
    <h3 className="permission"><ShieldAlert size={18} />Administrator access required</h3>
    <p>This unsigned preview uses a separate reader to index names, paths, dates and sizes on {volume}, including protected folders. Approve orbit-reader.exe only if you trust the package.</p>
    <p>The index stays on this PC. MCP access requires sharing this drive and separately allowing elevated indexes.</p>
    <p>{watch ? 'The elevated reader will check for changes every minute until you stop monitoring or close Orbit.' : 'Orbit and Windows will each ask for approval. The elevated reader will close when the scan finishes.'}</p>
  </>;
}

export default function RescanRequest({ busy, onClose, onStart }: {
  busy: boolean; onClose: () => void; onStart: (request: ScanRequest) => void;
}) {
  const [text, setText] = useState('');
  const [review, setReview] = useState<Target>();
  const [error, setError] = useState('');
  const [checking, setChecking] = useState(false);
  const pending = useRef(false);
  const input = useRef<HTMLTextAreaElement>(null);
  const details = useRef<HTMLDListElement>(null);

  useEffect(() => { (review ? details.current : input.current)?.focus(); }, [review]);
  // Discard any pending catalog check if the dialog closes or Orbit becomes busy.
  useLayoutEffect(() => () => { pending.current = false; }, [busy]);
  function cancel() { pending.current = false; onClose(); }

  async function check() {
    if (busy || checking || pending.current) return;
    const target = review ?? parse(text);
    if (!target) { setError('Unrecognized request. Paste only the rescan request JSON from your agent.'); return; }
    setError('');
    setChecking(true);
    pending.current = true;
    // Another Orbit process can replace the index while this dialog is open.
    const result = await api.locations().then(catalog => match(target, catalog))
      .catch(() => 'Orbit couldn’t verify the saved scan. Try again.');
    setChecking(false);
    if (!pending.current) return;
    pending.current = false;
    if (typeof result === 'string') { setReview(undefined); setError(result); }
    else if (!review) setReview(result);
    else onStart({ volume: result.volume, fast: result.journal, watch: false, expectedScan: result.scanned });
  }

  return <Dialog title="Review rescan request" onClose={cancel}>
    {review ? <>
      <dl className="rescan-details" ref={details} tabIndex={-1}>
        <dt>{isDrive(review.volume) ? 'Entire drive' : 'Folder'}</dt><dd dir="ltr">{absolute(review.volume)}</dd>
        <dt>Method</dt><dd>{review.journal ? 'Fast NTFS' : 'Standard'} · One scan</dd>
        <dt>Last scan</dt><dd>{new Date(review.scanned * 1000).toISOString().replace('T', ' ').replace('.000Z', ' UTC')}</dd>
      </dl>
      <p className="switch-warning">Agents with existing MCP access to this location will see updated names, paths, sizes and dates.</p>
      {review.journal && <FastAccess volume={review.volume} watch={false} />}
    </> : <>
      <p>Paste the request JSON from your agent. Check the location and scan method before you approve.</p>
      <textarea ref={input} aria-label="Rescan request JSON" className="rescan-json" rows={4} spellCheck={false}
        autoComplete="off" readOnly={checking} value={text} onChange={e => { setText(e.target.value); setError(''); }} />
    </>}
    {(busy || error) && <p role="alert" className="switch-warning">{busy ? 'Finish the current scan or stop monitoring first.' : error}</p>}
    <footer>
      {!review && <button className="action" onClick={cancel}>Cancel</button>}
      <button key={review ? 'confirm' : 'review'} className="action primary" disabled={busy || checking || !text.trim()}
        onKeyDown={e => { if (review && e.key === 'Enter') e.preventDefault(); }} onClick={check}>
        {checking ? 'Checking…' : !review ? 'Review request' : review.journal ? 'Continue to approval' : 'Start standard scan'}
      </button>
      {review && <button className="action" onClick={cancel}>Cancel</button>}
    </footer>
  </Dialog>;
}
