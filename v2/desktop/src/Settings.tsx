import { useEffect, useState } from 'react';
import { BookOpen, ChartPie, ChevronRight, LayoutDashboard, Monitor } from 'lucide-react';
import type { MapMode } from './api';
import { Dialog } from './presentation';
import './Settings.css';

const displayKey = 'orbit.v2.display';
const initialLayout = { left: true, right: true, split: 56 };
type Layout = typeof initialLayout;

function readDisplay() {
  try {
    const saved = JSON.parse(localStorage.getItem(displayKey) ?? '{}');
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

function Guide({ onClose }: { onClose: () => void }) {
  return <>
    <div><h3>Your first scan</h3><p>Orbit measures disk usage without changing your files.</p></div>
    <ol className="guide-steps">
      <li><strong>Choose a location</strong><p>Select a drive and click <b>Standard scan</b>. For a smaller scan, press <kbd>Ctrl+O</kbd> and choose a local folder. A new folder starts scanning immediately.</p></li>
      <li><strong>Check the results</strong><p>Look at <b>Skipped</b> for items Windows couldn’t read. Fast NTFS scans are optional and require administrator approval to include protected locations.</p></li>
      <li><strong>Explore the map</strong><p>Click an item to inspect it or double-click a folder to open it. Use <kbd>Ctrl+F</kbd> to search and <kbd>F5</kbd> to refresh the scan.</p></li>
    </ol>
    <p>Orbit keeps names, paths, dates and sizes in a local index. Sharing with an agent is optional.</p>
    <div className="settings-actions"><button className="action primary" onClick={onClose}>Back to Orbit <ChevronRight size={15} /></button></div>
  </>;
}

const sections = [
  ['guide', 'Get started', BookOpen],
  ['display', 'Display', Monitor],
] as const;

type Props = { guide: boolean; display: Display; onClose: () => void };

export default function Settings({ guide, display, onClose }: Props) {
  const [section, setSection] = useState<typeof sections[number][0]>(guide ? 'guide' : 'display');
  return <Dialog title="Settings" onClose={onClose}>
    <div className="settings-body">
      <nav aria-label="Settings sections">
        {sections.map(([id, name, Icon]) => <button key={id} aria-pressed={section === id} onClick={() => setSection(id)}>
          <Icon size={16} />{name}
        </button>)}
      </nav>
      <section className="settings-content" key={section}>
        {section === 'guide' && <Guide onClose={onClose} />}
        {section === 'display' && <DisplayOptions display={display} />}
      </section>
    </div>
  </Dialog>;
}
