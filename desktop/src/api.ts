import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

export type Item = {id:string; parentId:string; name:string; path:string; isDirectory:boolean; bytes:number; allocated:number; modifiedUtc:number; files:number; reparse:boolean};
export type Summary = {volume:string; scanned:number; skipped:number; journal:boolean; estimated:boolean; bytes:number; allocated:number; files:number};
export type Drive = {volume:string; name:string; total:number; free:number; ntfs:boolean};
export type Location = {name:string; path:string};
export type Change = {path:string; previous:number; current:number; delta:number};
export type Comparison = {baselineDay:number; currentDay:number; changes:Change[]};
export type Search = {parent?:string; query?:string; minBytes?:number; beforeUtc?:number; foldersOnly?:boolean; filesOnly?:boolean; limit?:number; offset?:number};
export type Progress = {volume:string; stage:string; count:number};
export type MapMode = 'sunburst' | 'treemap';
export type McpSetup = {executable:string; available:boolean; indexDir:string|null};
export type MapProps = {root:Item; items:Item[]; mode:MapMode; selectedId?:string; onSelect:(item:Item)=>void; onOpen:(item:Item)=>void; onUp:()=>void};
export const api = {
  mcpSetup: () => invoke<McpSetup>('mcp_setup'),
  locations: () => invoke<{drives:Drive[]; folders:Location[]; scans:Summary[]; readerError:string|null}>('locations'),
  pick: () => invoke<string|null>('pick_folder'),
  scan: (volume:string, fast=false, force=false, watch=false, expectedScan?:number) =>
    invoke<Summary>('scan',{volume,fast,force,watch,...(expectedScan === undefined ? {} : {expectedScan})}),
  stop: () => invoke<void>('stop'),
  progress: (callback:(progress:Progress)=>void) => listen<Progress>('scan-progress', e=>callback(e.payload)),
  updated: (callback:(scan:Summary)=>void) => listen<Summary>('scan-updated', e=>callback(e.payload)),
  get: (volume:string,id:string) => invoke<Item>('get',{volume,id}),
  folder: (volume:string,id:string) => invoke<[Item[],Item[]]>('folder_view',{volume,id}),
  search: (volume:string,query:Search) => invoke<Item[]>('search',{volume,query}),
  tree: (volume:string,parent:string) => invoke<Item[]>('tree',{volume,parent}),
  growth: (volume:string,days:number) => invoke<Comparison>('growth',{volume,days}),
  reveal: (volume:string,item:Item) => invoke<void>('reveal',{volume,id:item.id,expectedPath:item.path}),
};
