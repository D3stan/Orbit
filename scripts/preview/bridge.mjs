// Playwright serializes this function into the page. Keep all fixtures inside it.
export function installBridge({ indexed, now, readerError = null, journal = true, estimated = false, mcpAvailable = true, indexDir = null, scanError = null }) {
  const volume = 'O:';
  const scanned = now / 1000 - 3600;
  const GiB = 1024 ** 3;
  const MiB = 1024 ** 2;
  const entries = [];
  // Leaf sizes in MiB. Derive folder totals and paths from the same hierarchy
  // for the list, the map and the comparison view.
  function add(parent, name, contents) {
    const isDirectory = typeof contents === 'object';
    const item = {
      id: String(entries.length + 5), parentId: parent?.id ?? '0', name,
      path: parent ? `${parent.path.replace(/\\$/, '')}\\${name}` : `${volume}\\`,
      isDirectory, reparse: false, bytes: 0, allocated: 0, files: 0, modifiedUtc: 0,
    };
    entries.push(item);
    if (isDirectory) {
      for (const [childName, value] of Object.entries(contents)) {
        const child = add(item, childName, value);
        item.bytes += child.bytes;
        item.allocated += child.allocated;
        item.files += child.files;
        item.modifiedUtc = Math.max(item.modifiedUtc, child.modifiedUtc);
      }
    } else {
      item.bytes = contents * MiB;
      item.allocated = Math.ceil(item.bytes / 4096) * 4096;
      item.files = 1;
      item.modifiedUtc = scanned - (entries.length * 13 % 180) * 86400;
    }
    return item;
  }
  const root = add(null, volume, {
    'Studio Projects': {
      'North Coast': { Footage: { 'Sunset.mov': 28900, 'Inlet.mov': 21500 }, 'Final cut.mp4': 9400 },
      'Sky Atlas': { 'Night sky.tif': 12432, 'Composites.zip': 8800, 'Eclipse.tif': 5600 },
      'Field Notes': { 'Interview.wav': 3524, 'Timelapse.mp4': 5189 },
    },
    'Media Library': {
      Photos: { 'Spring.zip': 14670, 'Winter.zip': 10348, 'Autumn.zip': 9072 },
      Audio: { 'Live set.flac': 2840, 'Nature.wav': 5400 },
      Movies: { 'Highlands.mkv': 9230, 'Desert.mkv': 6892 },
    },
    Backups: { 'January.img': 20856, 'February.img': 17645, 'March.img': 15100 },
    Applications: { Design: { 'Textures.pak': 10700, 'Fonts.pak': 1240 }, 'Editor.dat': 8798, 'Models.bin': 6570 },
    Downloads: { 'Installer.iso': 7820, 'Reference photos.zip': 6346, 'Archive.7z': 4500 },
    'Build Cache': { 'Debug.zip': 5900, 'Release.zip': 3926, 'Symbols.zip': 2300 },
    Documents: { 'Research.pdf': 540, 'Charts.xlsx': 10, 'Sketches.zip': 2870 },
    'Workspace.img': 2240,
    Exports: { 'Proof.pdf': 165, 'Review.mp4': 1670 },
    Templates: { 'Slides.pptx': 95, 'Layout.psd': 470 },
    'Inventory.csv': 2.25,
  });
  const summary = { volume, scanned, skipped: 0, journal, estimated,
    bytes: root.bytes, allocated: root.allocated, files: root.files };
  const locations = {
    readerError,
    drives: [{ volume, name: 'Studio SSD', total: 512 * GiB, free: 512 * GiB - root.allocated, ntfs: true }],
    folders: ['Documents', 'Downloads', 'Media Library'].map(name => ({ name, path: `${volume}\\${name}` })),
    scans: indexed ? [summary] : [],
  };

  function search({ parent, query = '', minBytes = 0, beforeUtc, foldersOnly, filesOnly, limit, offset = 0 }) {
    return entries.filter(item => item !== root && (parent == null || item.parentId === parent)
      && item.name.toLowerCase().includes(query.toLowerCase()) && item.bytes >= minBytes
      && (!beforeUtc || item.modifiedUtc < beforeUtc)
      && (!foldersOnly || item.isDirectory) && (!filesOnly || !item.isDirectory))
      .sort((a, b) => b.bytes - a.bytes || Number(a.id) - Number(b.id))
      .slice(offset, offset + Math.min(limit || 100, 500));
  }
  function growth(days) {
    const currentDay = Math.floor(scanned / 86400);
    const changes = [
      ['North Coast', 8064], ['Build Cache', -3120], ['Downloads', 1720], ['Backups', -420],
    ].map(([name, size]) => {
      const { path, bytes: current } = entries.find(item => item.name === name);
      const delta = size * MiB;
      return { path, previous: current - delta, current, delta };
    });
    return { baselineDay: currentDay - days, currentDay, changes };
  }

  const listeners = new Map();
  const callbacks = new Map();
  let nextId = 1;
  function unregisterListener(event, id) {
    listeners.delete(id);
    callbacks.delete(id);
  }
  function emit(event, payload) {
    for (const [id, type] of listeners) {
      if (type === event) callbacks.get(id)?.({ event, id, payload: structuredClone(payload) });
    }
  }
  function command(cmd, args) {
    switch (cmd) {
      case 'plugin:event|listen':
        listeners.set(args.handler, args.event);
        return args.handler;
      case 'plugin:event|unlisten': return unregisterListener(args.event, args.eventId);
      case 'locations': return locations;
      case 'mcp_setup': return { executable: 'C:\\Orbit Tools\\orbit-mcp.exe', available: mcpAvailable, indexDir };
      case 'pick_folder': return null;
      case 'stop': case 'reveal': return;
    }
    if (args.volume !== volume) throw new Error(`Unexpected preview volume for ${cmd}: ${args.volume}`);
    switch (cmd) {
      case 'scan':
        emit('scan-progress', { volume, stage: 'Indexing', count: entries.length });
        locations.scans = [summary];
        emit('scan-updated', summary);
        return summary;
      case 'get': {
        const item = entries.find(item => item.id === args.id);
        if (!item) throw new Error(`Unknown preview item: ${args.id}`);
        return item;
      }
      case 'tree': {
        const ids = new Set([args.parent]);
        return entries.filter(item => {
          if (!ids.has(item.parentId)) return false;
          ids.add(item.id);
          return true;
        });
      }
      case 'folder_view': {
        const ancestors = [];
        let id = args.id;
        while (id !== '0') {
          const item = command('get', { volume, id });
          ancestors.unshift(item);
          id = item.parentId;
        }
        return [ancestors, command('tree', { volume, parent: args.id })];
      }
      case 'search': return search(args.query);
      case 'growth': return growth(args.days);
      default: throw new Error(`Missing preview command: ${cmd}`);
    }
  }
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener };
  window.__TAURI_INTERNALS__ = {
    transformCallback(callback) {
      const id = nextId++;
      callbacks.set(id, callback);
      return id;
    },
    async invoke(cmd, args = {}) {
      if (cmd === 'scan' && args.fast && scanError) throw new Error(scanError);
      try {
        return structuredClone(command(cmd, args));
      } catch (error) {
        console.error(error.message);
        throw error;
      }
    },
  };
}
