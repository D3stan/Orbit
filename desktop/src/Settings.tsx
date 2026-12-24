import { useEffect, useRef, useState } from 'react';
import {
  BookOpen, ChartPie, ChevronLeft, ChevronRight, Copy, Folder, HardDrive, LayoutDashboard,
  LockKeyhole, Monitor, Plug, ShieldAlert,
} from 'lucide-react';
import { api, type MapMode, type McpSetup, type Summary } from './api';
import { clients, configuration, parseExclusions, type Client } from './mcpConfig';
import { date, Dialog, isDrive, message } from './presentation';
import './Settings.css';

const displayKey = 'orbit.display';
const initialLayout = { left: true, right: true, split: 56 };
type Layout = typeof initialLayout;

function readDisplay() {
  try {
    const saved = JSON.parse(localStorage.getItem(displayKey) ?? localStorage.getItem('orbit.v2.display') ?? '{}');
    const layout = saved.remember === true ? saved.layout : undefined;
    return {
      defaultMap: saved.defaultMap === 'treemap' ? 'treemap' : 'sunburst',
      remember: saved.remember === true,
      layout: {
        left: layout?.left !== false,
        right: layout?.right !== false,
        split: Number.isInteger(layout?.split) && layout.split >= 25 && layout.split <= 77 ? layout.split : initialLayout.split,
      },
    } as const;
  } catch {
    return { defaultMap: 'sunburst', remember: false, layout: initialLayout } as const;
  }
}

export function useDisplay() {
  const [initial] = useState(readDisplay);
  const [defaultMap, setDefaultMap] = useState<MapMode>(initial.defaultMap);
  const [mode, setMode] = useState<MapMode>(initial.defaultMap);
  const [remember, setRemember] = useState(initial.remember);
  const [layout, setLayout] = useState<Layout>(initial.layout);
  const [saved, setSaved] = useState(true);
  const persistedLayout = remember ? layout : undefined;

  useEffect(() => {
    try {
      localStorage.setItem(displayKey, JSON.stringify({ defaultMap, remember, layout: persistedLayout }));
      setSaved(true);
    } catch { setSaved(false); }
  }, [defaultMap, remember, persistedLayout]);

  function update(values: Partial<Layout>) { setLayout(old => ({ ...old, ...values })); }
  function chooseMap(map: MapMode) { setDefaultMap(map); setMode(map); }
  function reset() { chooseMap('sunburst'); setRemember(false); setLayout(initialLayout); }
  return { defaultMap, chooseMap, remember, setRemember, saved, reset, mode, setMode, layout, update };
}

type Display = ReturnType<typeof useDisplay>;

function DisplayOptions({ display }: { display: Display }) {
  return <>
    <div>
      <h3 id="default-map">Default map</h3>
      <p>Applies now and when Orbit opens. The toolbar switches maps for this session.</p>
    </div>
    <div className="map-choices" role="radiogroup" aria-labelledby="default-map">
      {(['sunburst', 'treemap'] as const).map(map => <label key={map}>
        {map === 'sunburst' ? <ChartPie /> : <LayoutDashboard />}
        {map === 'sunburst' ? 'Sunburst' : 'Treemap'}
        <input type="radio" name="default-map" checked={display.defaultMap === map} onChange={() => display.chooseMap(map)} />
      </label>)}
    </div>
    <label className="settings-check settings-card">
      <input type="checkbox" checked={display.remember} onChange={e => display.setRemember(e.target.checked)}
        aria-label="Remember layout" aria-describedby="layout-description" />
      <span><strong>Remember layout</strong>
        <span id="layout-description">Restore the map height and which side panels are open on this PC. Narrow windows use temporary drawers.</span>
      </span>
    </label>
    <div className="settings-actions">
      <button className="action" onClick={display.reset}>Reset display</button>
      {display.saved ? <p>Changes save automatically on this PC.</p> :
        <p role="alert">Orbit couldn’t save these changes. They apply until you close the app.</p>}
    </div>
  </>;
}

function Guide({ onClose, onSetup }: { onClose: () => void; onSetup: () => void }) {
  return <>
    <div><h3>Your first scan</h3><p>Orbit measures disk usage without changing your files.</p></div>
    <ol className="guide-steps">
      <li><strong>Choose a location</strong><p>Select a drive and click <b>Standard scan</b>. For a smaller scan, press <kbd>Ctrl+O</kbd> and choose a local folder. A new folder starts scanning immediately.</p></li>
      <li><strong>Check the results</strong><p>Look at <b>Skipped</b> for items Windows couldn’t read. Fast NTFS scans are optional and require administrator approval to include protected locations.</p></li>
      <li><strong>Explore the map</strong><p>Click an item to inspect it or double-click a folder to open it. Use <kbd>Ctrl+F</kbd> to search and <kbd>F5</kbd> to refresh the scan.</p></li>
    </ol>
    <p>Orbit keeps names, paths, dates and sizes in a local index. Sharing with an agent is optional.</p>
    <div className="settings-actions">
      <button className="action primary" onClick={onClose}>Back to Orbit <ChevronRight size={15} /></button>
      <button className="action" onClick={onSetup}><Plug size={15} />Set up MCP</button>
    </div>
  </>;
}

function ConfigPreview({ output, command }: { output: string; command: boolean }) {
  const text = useRef<HTMLTextAreaElement>(null);
  const [feedback, setFeedback] = useState('');
  async function copy() {
    try {
      await navigator.clipboard.writeText(output);
      setFeedback('Copied to clipboard.');
    } catch {
      text.current?.focus();
      text.current?.select();
      setFeedback('Clipboard unavailable. Press Ctrl+C to copy the selected text.');
    }
  }
  return <div className="config-preview">
    <textarea aria-label={command ? 'PowerShell command' : 'MCP configuration'} spellCheck={false} readOnly ref={text} value={output} />
    <div className="settings-actions">
      <button className="action primary" onClick={copy}><Copy size={15} />{command ? 'Copy command' : 'Copy configuration'}</button>
      <p role="status">{feedback}</p>
    </div>
  </div>;
}

function McpWizard({ scans }: { scans: Summary[] }) {
  // A live change to the available scans resets the scope, but keep exclusions for review.
  const [excluded, setExcluded] = useState('');
  const scope = JSON.stringify(scans.map(s => [s.volume, s.journal, s.estimated]).sort());
  return <ShareSetup key={scope} scans={scans} excluded={excluded} setExcluded={setExcluded} />;
}

function ShareSetup({ scans, excluded, setExcluded }: { scans: Summary[]; excluded: string; setExcluded: (value: string) => void }) {
  const [setup, setSetup] = useState<McpSetup>();
  const [error, setError] = useState('');
  const [attempt, setAttempt] = useState(0);
  const [roots, setRoots] = useState<string[]>([]);
  const [consent, setConsent] = useState(false);
  const [preview, setPreview] = useState(false);
  const [client, setClient] = useState<Client>('OpenCode');
  const heading = useRef<HTMLHeadingElement>(null);
  const selected = scans.filter(scan => !scan.estimated && roots.includes(scan.volume));
  const fast = selected.some(scan => scan.journal);
  const exclusions = parseExclusions(excluded, selected);
  const ready = setup?.available && exclusions.paths && (!fast || consent);

  useEffect(() => {
    let stale = false;
    api.mcpSetup().then(result => { if (!stale) setSetup(result); })
      .catch(e => { if (!stale) setError(message(e) || 'Could not find the MCP server.'); });
    return () => { stale = true; };
  }, [attempt]);

  useEffect(() => {
    heading.current?.focus({ preventScroll: true });
    heading.current?.parentElement?.scrollTo(0, 0);
  }, [preview]);

  function toggle(volume: string, checked: boolean) {
    setRoots(checked ? [...roots, volume] : roots.filter(root => root !== volume));
    // The elevated flag applies to the entire command. Reconfirm any change of scope.
    setConsent(false);
  }

  if (preview && ready) {
    const command = client === 'Claude Code';
    const output = configuration(client, setup, selected, exclusions.paths, consent);
    return <>
      <h3 ref={heading} tabIndex={-1}>2. Configure your client</h3>
      <div className="client-choices" role="group" aria-label="MCP client">
        {clients.map(name => <button key={name} aria-pressed={name === client}
          onClick={() => setClient(name)}>{name}</button>)}
      </div>
      <div>
        {command ? <p>Review this command, then run it in PowerShell from your project folder. Claude Code adds Orbit for you in that project only.</p> :
          <p>Merge <code>orbit</code> into {client === 'OpenCode' ? <><code>mcp.servers</code> in <code>opencode.json</code></> : <><code>mcpServers</code> in your client’s JSON settings</>}. Keep your other servers. If starting with an empty file, paste the full JSON.</p>}
        {fast && <p className="fast-warning">Fast access includes future elevated replacements for every selected location.</p>}
      </div>
      <ConfigPreview key={output} output={output} command={command} />
      <div>
        <strong>{command ? 'After setup, ask Claude Code' : 'Save the configuration and ask your agent'}</strong>
        <p className="agent-prompt">Use Orbit’s orbit_volumes tool to list the scans you can access.</p>
        <p>{selected.length ? 'Check that only the selected locations appear.' : 'With no locations selected, expect an empty list.'}</p>
        {command ? <p>Check the connection with <code>claude mcp get orbit</code>. To revoke access, run <code>claude mcp remove orbit</code> in the same folder.</p> :
          <p>To revoke access, remove the Orbit entry. {client === 'OpenCode' ? <>OpenCode reloads settings on save. Check the connection with <code>opencode mcp list</code>.</> : 'Reload your client’s configuration after changes.'}</p>}
      </div>
      <div className="settings-actions"><button className="action" onClick={() => setPreview(false)}><ChevronLeft size={15} />Back to scans</button></div>
    </>;
  }

  return <>
    <h3 ref={heading} tabIndex={-1}>1. Choose indexed scans</h3>
    <div className="mcp-privacy"><LockKeyhole size={16} /><p>Orbit’s read-only MCP server shares indexed names, paths, sizes and dates. It cannot read file contents. Your client may send metadata to a model provider. This wizard only generates text. It never runs commands or edits your client.</p></div>
    {error || (setup && !setup.available) ? <div className="settings-card server-error">
      <p role="alert">{error || <>MCP server unavailable at <code>{setup?.executable}</code>. Keep orbit-mcp.exe beside the desktop app in the same trusted package.</>}</p>
      <button className="action" onClick={() => { setError(''); setSetup(undefined); setAttempt(attempt + 1); }}>Check again</button>
    </div> : !setup && <p role="status">Checking for orbit-mcp.exe…</p>}
    {scans.length ? <div className="settings-card scan-picker" role="group" aria-label="Indexed scans">
      {scans.map((scan, index) => <label key={scan.volume} className="settings-check">
          <input type="checkbox" aria-label={`Share ${scan.volume}`} disabled={scan.estimated} checked={roots.includes(scan.volume)}
          aria-describedby={`scan-kind-${index}`} onChange={e => toggle(scan.volume, e.target.checked)} />
        {isDrive(scan.volume) ? <HardDrive size={17} /> : <Folder size={17} />}
        <span><strong>{scan.volume}</strong><span>{date(scan.scanned)}</span></span>
        <small id={`scan-kind-${index}`} className={scan.journal ? 'amber' : 'muted'}>{scan.estimated ? 'Estimate · local only' : scan.journal ? 'Fast' : 'Standard'}</small>
      </label>)}
    </div> : <div className="settings-card no-scans"><strong>No indexed scans yet</strong>
      <p>Close Settings and scan a drive or folder first. You can also test the connection with no scans shared.</p></div>}
    {(selected.length > 0 || excluded) && <div className="mcp-exclusions">
      <label htmlFor="excluded-folders"><strong>Exclude folders</strong> <span className="muted">(optional, one absolute path per line)</span></label>
      <textarea id="excluded-folders" rows={2} spellCheck={false} placeholder="O:\Private" value={excluded}
        aria-invalid={!!exclusions.error} aria-describedby={exclusions.error ? 'exclusion-error exclusion-help' : 'exclusion-help'}
        onChange={e => { setExcluded(e.target.value); setConsent(false); }} />
      {exclusions.error && <p id="exclusion-error" role="alert">{exclusions.error}</p>}
      <p id="exclusion-help">This server hides each excluded folder and all paths under it. Growth comparisons are unavailable for scans with exclusions.</p>
    </div>}
    {fast && <label className="settings-check settings-card elevated-consent">
      <input type="checkbox" aria-label="Allow Fast indexes" checked={consent} aria-describedby="fast-warning" onChange={e => setConsent(e.target.checked)} />
      <span><strong><ShieldAlert size={15} /> Allow Fast indexes</strong>
        <span id="fast-warning">This can expose protected paths. It also allows future elevated scans that replace Standard indexes at <b>any selected location</b>.</span></span>
    </label>}
    <p>Each selection shares the entire scan and future updates except for excluded folders. Closing this wizard clears your choices.</p>
    <div className="settings-actions">
      <button className="action primary" disabled={!ready} onClick={() => setPreview(true)}>
        Generate configuration <ChevronRight size={15} />
      </button>
      <p role="status">{selected.length ? `${selected.length} selected` : 'No scans selected'}</p>
    </div>
  </>;
}

const sections = [
  ['guide', 'Get started', BookOpen],
  ['display', 'Display', Monitor],
  ['mcp', 'MCP setup', Plug],
] as const;

type Props = { guide: boolean; display: Display; scans: Summary[]; onClose: () => void };

export default function Settings({ guide, display, scans, onClose }: Props) {
  const [section, setSection] = useState<typeof sections[number][0]>(guide ? 'guide' : 'display');
  const [opener] = useState(() => document.activeElement);
  useEffect(() => () => {
    if (opener instanceof HTMLElement && opener.isConnected) opener.focus({ preventScroll: true });
  }, [opener]);
  return <Dialog title="Settings" onClose={onClose}>
    <div className="settings-body">
      <nav aria-label="Settings sections">
        {sections.map(([id, name, Icon]) => <button key={id} aria-pressed={section === id} onClick={() => setSection(id)}>
          <Icon size={16} />{name}
        </button>)}
      </nav>
      <section className="settings-content" key={section}>
        {section === 'guide' && <Guide onClose={onClose} onSetup={() => setSection('mcp')} />}
        {section === 'display' && <DisplayOptions display={display} />}
        {section === 'mcp' && <McpWizard scans={scans} />}
      </section>
    </div>
  </Dialog>;
}
