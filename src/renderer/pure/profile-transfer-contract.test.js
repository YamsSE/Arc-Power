import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const root = new URL('../../../', import.meta.url);
const FILE_CHANNELS = ['profiles-export-file', 'profiles-import-file'];
const SORTED_PROFILE_CHANNELS = [
  'profiles-export',
  'profiles-export-file',
  'profiles-import',
  'profiles-import-file',
  'profiles-list',
];

function readText(relativePath) {
  return readFileSync(new URL(relativePath, root), 'utf8');
}

function uniqueSorted(channels) {
  return [...new Set(channels)].sort();
}

function quotedChannels(source, call) {
  return uniqueSorted([...source.matchAll(new RegExp("ipcRenderer\\." + call + "\\('([^']+)'", 'g'))].map((match) => match[1]));
}

function parseRoleObject(source, exportName) {
  const marker = "export const " + exportName + " = Object.freeze(";
  const markerAt = source.indexOf(marker);
  if (markerAt < 0) throw new Error("missing " + exportName);
  let index = markerAt + marker.length;
  const skip = () => {
    while (index < source.length) {
      const char = source[index];
      if (/\s/.test(char)) {
        index += 1;
        continue;
      }
      if (source.startsWith('//', index)) {
        const newline = source.indexOf('\n', index);
        index = newline < 0 ? source.length : newline + 1;
        continue;
      }
      if (source.startsWith('/*', index)) {
        const close = source.indexOf('*/', index + 2);
        index = close < 0 ? source.length : close + 2;
        continue;
      }
      return;
    }
  };
  skip();
  if (source[index] !== '{') throw new Error(exportName + " does not open an object");
  index += 1;
  const table = {};
  skip();
  while (source[index] !== '}') {
    let key;
    if (source[index] === "'" || source[index] === '"') {
      const quote = source[index];
      const close = source.indexOf(quote, index + 1);
      if (close < 0) throw new Error("unterminated key in " + exportName);
      key = source.slice(index + 1, close);
      index = close + 1;
    } else {
      const match = /^[A-Za-z0-9_-]+/.exec(source.slice(index));
      if (!match) throw new Error("bad key in " + exportName + " at " + index);
      key = match[0];
      index += key.length;
    }
    skip();
    if (source[index] !== ':') throw new Error("expected colon after " + key);
    index += 1;
    skip();
    if (source[index] !== '[') throw new Error("expected array for " + key);
    const close = source.indexOf(']', index);
    if (close < 0) throw new Error("unterminated array for " + key);
    const values = [...source.slice(index + 1, close).replace(/\/\/[^\n]*/g, '').matchAll(/['"]([^'"]+)['"]/g)]
      .map((match) => match[1]);
    table[key] = values;
    index = close + 1;
    skip();
    if (source[index] === ',') {
      index += 1;
      skip();
    }
  }
  return table;
}

function contractSets(preload, rolesSource) {
  const invokeChannels = quotedChannels(preload, 'invoke');
  const preloadEvents = quotedChannels(preload, 'on');
  const roleChannels = parseRoleObject(rolesSource, 'TAURI_ROLE_CHANNELS');
  const roleEvents = parseRoleObject(rolesSource, 'TAURI_ROLE_EVENTS');
  return {
    invokeChannels,
    eventChannels: uniqueSorted([...preloadEvents, ...Object.values(roleEvents).flat()]),
    roleChannels: { main: invokeChannels, ...roleChannels },
    roleEvents: { main: preloadEvents, ...roleEvents },
  };
}

test('profile file methods are no-argument invokes with no path', () => {
  const preload = readText('src/preload.cjs');
  const block = [
    "  profilesImport: (payload) => ipcRenderer.invoke('profiles-import', payload),",
    "  profilesExportFile: () => ipcRenderer.invoke('profiles-export-file'),",
    "  profilesImportFile: () => ipcRenderer.invoke('profiles-import-file'),",
  ].join('\n');
  assert.ok(preload.includes(block), 'file methods follow profilesImport exactly and pass no argument');
  assert.match(preload, /profilesExport: \(\) => ipcRenderer\.invoke\('profiles-export'\),/);
  for (const channel of FILE_CHANNELS) {
    assert.equal(preload.includes("ipcRenderer.invoke('" + channel + "',"), false, channel + ' has no second argument');
  }
  for (const line of block.split('\n').slice(1)) {
    assert.equal(line.includes('path'), false, line);
  }
});

test('generated bridge contract equals the preload and role sources', () => {
  const sets = contractSets(readText('src/preload.cjs'), readText('src/shared/tauri-roles.js'));
  const generated = JSON.parse(readText('src-tauri/generated/bridge-contract.json'));
  assert.equal(sets.invokeChannels.length, 188);
  assert.equal(sets.roleChannels.main.length, 188);
  assert.deepEqual(sets.roleChannels.main, sets.invokeChannels);
  assert.equal(sets.roleEvents.main.length, 23);
  assert.equal(sets.eventChannels.length, 24);
  for (const channels of [sets.invokeChannels, sets.eventChannels, sets.roleEvents.main]) {
    assert.deepEqual(channels, [...channels].sort());
  }
  const indexes = SORTED_PROFILE_CHANNELS.map((channel) => sets.invokeChannels.indexOf(channel));
  assert.deepEqual(indexes.map((index) => index >= 0), [true, true, true, true, true]);
  for (let i = 1; i < indexes.length; i += 1) {
    assert.ok(indexes[i] > indexes[i - 1], SORTED_PROFILE_CHANNELS[i] + ' stays after ' + SORTED_PROFILE_CHANNELS[i - 1]);
  }
  assert.deepEqual(Object.entries(sets.roleChannels).filter(([role]) => role !== 'main').map(([role, channels]) => [role, channels.length]), [
    ['overlay', 8],
    ['advanced-overlay', 38],
    ['recording-toast', 0],
    ['recording-status-pill', 0],
    ['tray-menu', 1],
    ['splash', 2],
  ]);
  for (const channel of FILE_CHANNELS) {
    for (const [role, channels] of Object.entries(sets.roleChannels)) {
      if (role !== 'main') assert.equal(channels.includes(channel), false, channel + ' is not in ' + role);
    }
    for (const [role, events] of Object.entries(sets.roleEvents)) {
      assert.equal(events.includes(channel), false, channel + ' is not a ' + role + ' event');
    }
    assert.equal(sets.eventChannels.includes(channel), false, channel + ' is not a top-level event');
  }
  const preloadEvents = new Set(sets.roleEvents.main);
  assert.deepEqual(sets.eventChannels.filter((channel) => !preloadEvents.has(channel)), ['splash:update-status']);
  assert.deepEqual(generated, sets);
});
