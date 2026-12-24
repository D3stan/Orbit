import { useCallback, useEffect, useRef, useState } from 'react';
import { api, type Progress, type Summary } from './api';
import { message } from './presentation';

export type Catalog = Awaited<ReturnType<typeof api.locations>>;
export type ScanRequest = { volume: string; fast: boolean; watch: boolean; expectedScan?: number };
type ActiveScan = ScanRequest & { stopping: boolean; progress?: Progress; updated?: Summary };

export function useCatalog() {
  const [catalog, setCatalog] = useState<Catalog>({ drives: [], folders: [], scans: [], readerError: null });
  const [loading, setLoading] = useState(true);
  const [notice, setNotice] = useState('');
  const [active, setActive] = useState<ActiveScan>();
  const running = useRef<ActiveScan | undefined>(undefined);
  const generation = useRef(0);

  const refresh = useCallback(async (drivesOnly = false) => {
    const request = ++generation.current;
    try {
      const result = await api.locations();
      if (generation.current === request) {
        setCatalog(old => drivesOnly ? { ...result, scans: old.scans } : result);
      }
    } catch (error) {
      if (generation.current === request) setNotice(message(error));
    } finally {
      if (generation.current === request) setLoading(false);
    }
  }, []);

  // Watching sends a snapshot after each commit. A single scan also resolves
  // with that snapshot; do not reload the current view twice for one commit.
  const publish = useCallback((summary: Summary) => {
    const job = running.current;
    if (job && job.volume === summary.volume) {
      job.updated = summary;
      job.progress = undefined;
      setActive({ ...job });
    }
    setCatalog(old => {
      const previous = old.scans.find(s => s.volume === summary.volume);
      if (previous && (previous.scanned > summary.scanned || previous === summary)) return old;
      return { ...old, scans: [summary, ...old.scans.filter(s => s.volume !== summary.volume)] };
    });
    void refresh(true);
  }, [refresh]);

  useEffect(() => {
    let disposed = false;
    const cleanups: (() => void)[] = [];
    const subscribe = async (listen: () => Promise<() => void>) => {
      try {
        const unlisten = await listen();
        if (disposed) unlisten(); else cleanups.push(unlisten);
      } catch (error) {
        if (!disposed) setNotice(message(error));
      }
    };
    void subscribe(() => api.progress(progress => {
      const job = running.current;
      if (!disposed && job && job.volume === progress.volume && !job.stopping) {
        job.progress = progress;
        setActive({ ...job });
      }
    }));
    void subscribe(() => api.updated(summary => {
      if (!disposed && running.current) publish(summary);
    }));
    void refresh();
    return () => {
      disposed = true;
      generation.current++;
      cleanups.forEach(fn => fn());
    };
  }, [publish, refresh]);

  async function start(request: ScanRequest) {
    if (running.current) return;
    const job: ActiveScan = { ...request, stopping: false };
    running.current = job;
    setActive({ ...job });
    setNotice('');
    try {
      const result = await api.scan(job.volume, job.fast, false, job.watch, job.expectedScan);
      if (job.updated?.scanned !== result.scanned) publish(result);
      if (job.fast && !result.journal && !job.stopping) {
        setNotice('Scan saved. The NTFS change journal is unavailable on this drive. Monitoring is off.');
      }
    } catch (error) {
      setNotice(job.stopping ? (job.watch ? 'Monitoring stopped.' : 'Scan stopped.') : message(error));
    } finally {
      running.current = undefined;
      setActive(undefined);
    }
  }

  async function stop() {
    const job = running.current;
    if (!job || job.stopping) return;
    job.stopping = true;
    setActive({ ...job });
    try {
      await api.stop();
    } catch (error) {
      if (job === running.current) {
        job.stopping = false;
        setActive({ ...job });
        setNotice(message(error));
      }
    }
  }

  return { catalog, loading, notice, setNotice, active, refresh, start, stop };
}
