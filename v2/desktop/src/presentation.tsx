import { useEffect, useRef, type ReactNode } from 'react';
import { File, FileImage, FileText, Folder, FolderSymlink, X } from 'lucide-react';
import type { Drive, Item } from './api';

export const ROOT = '5';
export const palette = ['#4d96ff', '#32c6b2', '#9a7bff', '#67c985', '#ffa25e', '#ee709e', '#46b9ef', '#e5c45e'];

const integers = new Intl.NumberFormat();
const sizes = new Intl.NumberFormat(undefined, { minimumFractionDigits: 2, maximumFractionDigits: 2 });
const compactSizes = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });
const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB', 'EiB'];
const dates = new Intl.DateTimeFormat(undefined, {
  year: 'numeric', month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit', hourCycle: 'h23',
});
export const number = (value: number) => integers.format(value);
export function bytes(value: number, compact = false) {
  let i = 0;
  while (value >= 1024 && i < units.length - 1) { value /= 1024; i++; }
  return `${i ? (compact ? compactSizes : sizes).format(value) : number(value)} ${units[i]}`;
}
export const date = (seconds: number) => seconds > 0 && seconds <= 253402300799 ? dates.format(seconds * 1000) : '—';
export const percent = (value: number, total: number) => total > 0 ? `${(100 * value / total).toFixed(1)}%` : '—';
export const message = (error: unknown) => error instanceof Error ? error.message : String(error);
export const isDrive = (volume: string) => /^[a-z]:$/i.test(volume);
export const absolute = (volume: string) => isDrive(volume) ? volume + '\\' : volume;
export function title(volume: string, drive?: Drive) {
  if (!isDrive(volume)) return volume.split('\\').pop() || volume;
  const label = drive?.name.trim() || 'Local Disk';
  return label.includes(volume) ? label : `${label} (${volume})`;
}
export function kind(item: Item) {
  if (item.reparse) return 'Reparse point';
  if (item.isDirectory) return 'Folder';
  const ext = /\.([\w-]{1,10})$/.exec(item.name)?.[1];
  return ext ? `${ext.toUpperCase()} file` : 'File';
}

export function ItemIcon({ item, color, size = 16 }: { item: Item; color?: string; size?: number }) {
  if (item.isDirectory && !item.reparse) {
    return <Folder size={size} strokeWidth={1.5} color={color ?? palette[0]} fill={color ?? palette[0]} />;
  }
  const Icon = item.reparse ? FolderSymlink : /\.(png|jpe?g|webp|heic|gif|svg)$/i.test(item.name) ? FileImage :
    /\.(pdf|txt|docx?|md|rtf)$/i.test(item.name) ? FileText : File;
  return <Icon size={size} color={color ?? 'var(--muted)'} />;
}

export function Dialog({ title, onClose, children }: { title: string; onClose: () => void; children: ReactNode }) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = ref.current!;
    dialog.showModal();
    return () => dialog.close();
  }, []);
  return <dialog className="orbit-dialog" ref={ref} onCancel={onClose} aria-label={title}>
    <header><h2>{title}</h2><button className="icon-button" aria-label="Close" onClick={onClose}><X /></button></header>
    {children}
  </dialog>;
}
