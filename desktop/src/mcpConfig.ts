import type { McpSetup, Summary } from './api';

export const clients = ['OpenCode', 'Generic MCP', 'Claude Code'] as const;
export type Client = typeof clients[number];

// Windows reserves device names even with extensions (e.g. NUL.txt).
const device = /^(?:con|prn|aux|nul|conin\$|conout\$|(?:com|lpt)[1-9¹²³]) *(?:\.|$)/i;

function invalidPart(part: string) {
  // The trailing-dot check also rejects . and .. instead of resolving them.
  return !part || part.length > 255 || /[\p{Cc}\p{Cs}<>:"|?*]|[. ]$/u.test(part) || device.test(part);
}

// Match the server's conservative case mapping for exclusions only.
const exclusionKey = (path: string) => path.split('\\').map(part => part.replace(/[. ]+$/, '').toLowerCase().toUpperCase()).join('\\');

export function parseExclusions(text: string, selected: Summary[]) {
  const roots = selected.map(scan => exclusionKey(scan.volume));
  const paths: string[] = [];
  for (const [index, line] of text.split(/\r?\n/).entries()) {
    if (!line) continue;
    const at = `Line ${index + 1}: `;
    const path = line.replaceAll('/', '\\').replace(/\\$/, '');
    if (line.length > 32767 || !/^[a-z]:(?:\\|$)/i.test(path) || path.split('\\').slice(1).some(invalidPart)) {
      return { error: at + 'Use an absolute Windows folder path without . or .. segments or invalid names.' };
    }
    const key = exclusionKey(path);
    // Check every root, including separately shared folders inside a shared drive.
    if (roots.some(root => root === key || root.startsWith(key + '\\'))) {
      return { error: at + 'This would exclude an entire selected scan. Uncheck that scan instead.' };
    }
    if (!roots.some(root => key.startsWith(root + '\\'))) {
      return { error: at + 'Choose a folder inside a selected scan or remove this line.' };
    }
    paths.push(path);
  }
  return { paths };
}

function powerShellLiteral(value: string) {
  // PowerShell also treats typographic single quotes as string delimiters.
  return `'${value.replace(/['\u2018-\u201b]/g, '$&$&')}'`;
}

export function configuration(client: Client, setup: McpSetup, selected: Summary[], exclusions: string[], consent: boolean) {
  const value = client === 'Claude Code' ? powerShellLiteral : (text: string) => text;
  const args = selected.flatMap(scan => ['--share', value(scan.volume)]);
  for (const path of exclusions) args.push('--exclude', value(path));
  if (selected.some(scan => scan.journal)) {
    if (!consent) return '';
    args.push('--include-elevated');
  }
  if (client === 'Claude Code') {
    // --env is variadic. End its values with --transport before the server name.
    const env = setup.indexDir ? ['--env', value(`ORBIT_STORE_DIR=${setup.indexDir}`)] : [];
    return ['claude mcp add', ...env, '--transport stdio orbit --', value(setup.executable), ...args].join(' ');
  }
  const env = setup.indexDir ? { ORBIT_STORE_DIR: setup.indexDir } : undefined;
  const config = client === 'OpenCode'
    ? { $schema: 'https://opencode.ai/config.json', mcp: { servers: { orbit: { type: 'local', protocol: 'legacy', command: [setup.executable, ...args], environment: env } } } }
    : { mcpServers: { orbit: { command: setup.executable, args, env } } };
  return JSON.stringify(config, null, 2);
}
