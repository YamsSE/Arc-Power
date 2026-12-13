// Arc Power - Intel LE RGB user profiles (pure, DOM-free).
//
// Saved looks live in Arc Power (host sidecar), never on the card: the
// card only ever receives colours/effects through the intel-rgb-*
// channels. This module is the renderer's pure half of that contract:
// name validation, the exact one-line profile summary grammar, staged
// copy semantics, payload equality, and the startup decision. The host
// store (rgb_profile_store.rs) re-validates everything; this module
// never persists anything itself.

import {
  RGB_ZONES,
  rgbBoardFor,
  rgbHexToChannels,
  rgbZonesPayload,
  type RgbBoard,
  type RgbEffectArmed,
  type RgbEffectId,
  type RgbZonesState,
  type RgbZoneId,
} from './rgb-support.ts';

export const RGB_PROFILE_NAME_MAX = 40;
export const RGB_PROFILE_MAX_COUNT = 20;

export interface RgbProfileBoard {
  subsysVendor: number;
  subsysId: number | null;
  deviceId: string;
}

export interface RgbProfileEffect {
  kind: RgbEffectId;
  colourHex: string;
  speed: number;
  targets: RgbZoneId[];
}

export interface RgbStoredProfile {
  id: string;
  name: string;
  zones: RgbZonesState;
  effectArmed: RgbEffectArmed;
  effect: RgbProfileEffect;
  createdAt: string;
  updatedAt: string;
  board?: RgbProfileBoard;
}

export interface RgbProfileListData {
  profiles: RgbStoredProfile[];
  startupRgbProfileId: string | null;
  available: boolean;
}

export type RgbProfileNameValidation =
  | { ok: true; name: string }
  | { ok: false; reason: 'empty' | 'too-long' | 'duplicate'; duplicateId?: string };

/** Trimmed 1..40-char, case-insensitively unique (excluding `excludeId`). */
export function validateRgbProfileName(
  name: unknown,
  profiles: readonly RgbStoredProfile[],
  excludeId?: string,
): RgbProfileNameValidation {
  const trimmed = typeof name === 'string' ? name.trim() : '';
  if (trimmed.length === 0) return { ok: false, reason: 'empty' };
  if ([...trimmed].length > RGB_PROFILE_NAME_MAX) return { ok: false, reason: 'too-long' };
  const lowered = trimmed.toLowerCase();
  const clash = profiles.find((profile) => profile.id !== excludeId && profile.name.trim().toLowerCase() === lowered);
  if (clash) return { ok: false, reason: 'duplicate', duplicateId: clash.id };
  return { ok: true, name: trimmed };
}

export interface RgbProfileSaveInput {
  name: string;
  zones: RgbZonesState;
  effectArmed: RgbEffectArmed;
  effect: RgbProfileEffect;
  board?: RgbProfileBoard;
  id?: string;
}

function cloneZones(zones: RgbZonesState): RgbZonesState {
  return {
    fan1: { ...zones.fan1 },
    fan2: { ...zones.fan2 },
    back: { ...zones.back },
    ring: { ...zones.ring },
    logo: { ...zones.logo },
  };
}

/** Deep-copy the currently staged controls into a save input (never a
 *  reference to live page state, never the last-applied snapshot). */
export function rgbProfileSaveInput(input: {
  name: string;
  zones: RgbZonesState;
  effectArmed: RgbEffectArmed;
  effect: RgbProfileEffect;
  board?: RgbProfileBoard;
  id?: string;
}): RgbProfileSaveInput {
  const copy: RgbProfileSaveInput = {
    name: input.name,
    zones: cloneZones(input.zones),
    effectArmed: input.effectArmed,
    effect: {
      kind: input.effect.kind,
      colourHex: input.effect.colourHex,
      speed: input.effect.speed,
      targets: [...input.effect.targets],
    },
  };
  if (input.board) copy.board = { ...input.board };
  if (input.id) copy.id = input.id;
  return copy;
}

const COLOUR_ANCHORS: ReadonlyArray<{ name: string; rgb: [number, number, number] }> = [
  { name: 'white', rgb: [255, 255, 255] },
  { name: 'azure', rgb: [56, 182, 255] },
  { name: 'blue', rgb: [10, 132, 255] },
  { name: 'violet', rgb: [124, 92, 255] },
  { name: 'red', rgb: [255, 59, 48] },
  { name: 'orange', rgb: [255, 122, 26] },
  { name: 'amber', rgb: [255, 179, 0] },
  { name: 'green', rgb: [50, 215, 75] },
  { name: 'mint', rgb: [46, 230, 168] },
  { name: 'pink', rgb: [255, 92, 168] },
  { name: 'black', rgb: [0, 0, 0] },
];

function colourAnchorName(colourHex: string): string {
  const channels = rgbHexToChannels(colourHex) ?? [255, 255, 255];
  let bestName = 'white';
  let bestDistance = Number.POSITIVE_INFINITY;
  for (const anchor of COLOUR_ANCHORS) {
    const distance = Math.hypot(
      channels[0] - anchor.rgb[0],
      channels[1] - anchor.rgb[1],
      channels[2] - anchor.rgb[2],
    );
    if (distance < bestDistance) {
      bestDistance = distance;
      bestName = anchor.name;
    }
  }
  return bestDistance > 90 ? '#' + colourHex.replace(/^#/, '').toUpperCase() : bestName;
}

function rgbZoneSegment(label: string, zone: { on: boolean; colourHex: string; brightness: number }): string {
  if (!zone.on) return label + ' off';
  const suffix = zone.brightness !== 100 ? ' ' + String(zone.brightness) + '%' : '';
  return label + ' ' + colourAnchorName(zone.colourHex) + suffix;
}

function targetsText(targets: readonly RgbZoneId[]): string {
  const wanted = new Set(targets);
  if (RGB_ZONES.every((zone) => wanted.has(zone.id))) return 'all zones';
  const labels = RGB_ZONES.filter((zone) => wanted.has(zone.id)).map((zone) => zone.label);
  return labels.join(', ');
}

/** Exact one-line summary grammar (pinned by tests). */
export function rgbProfileSummary(profile: Pick<RgbStoredProfile, 'zones' | 'effectArmed' | 'effect'>): string {
  const zones = profile.zones;
  const parts: string[] = [];
  const sameFan = zones.fan1.on === zones.fan2.on
    && zones.fan1.colourHex.toLowerCase() === zones.fan2.colourHex.toLowerCase()
    && zones.fan1.brightness === zones.fan2.brightness;
  if (sameFan) {
    parts.push(rgbZoneSegment('Fans', zones.fan1));
  } else {
    parts.push(rgbZoneSegment('Fan 1', zones.fan1));
    parts.push(rgbZoneSegment('Fan 2', zones.fan2));
  }
  parts.push(rgbZoneSegment('Back', zones.back));
  parts.push(rgbZoneSegment('Ring', zones.ring));
  parts.push(zones.logo.on
    ? 'Logo white' + (zones.logo.brightness !== 100 ? ' ' + String(zones.logo.brightness) + '%' : '')
    : 'Logo off');
  if (profile.effectArmed === 'static') {
    parts.push('Static');
  } else {
    const effectName = profile.effectArmed === 'breathe' ? 'Breathe' : 'Rainbow';
    const targets = profile.effect.targets;
    let segment = targets.length === 0 ? effectName + ' · no zones' : effectName + ' ' + targetsText(targets);
    if (profile.effect.speed !== 5) segment += ' speed ' + String(profile.effect.speed);
    parts.push(segment);
  }
  return parts.join(' · ');
}

/** Boot-result failure line for the RGB page, or null when the slot
 *  is empty/applied (only `failed` renders a line — B6). */
export function rgbBootFailureLine(result: { status: string; profileName: string; effect: boolean } | null | undefined): string | null {
  if (!result || result.status !== 'failed') return null;
  return result.effect
    ? `The startup profile could not be started at the last start: “${result.profileName}”. Press Play below, or check the controller cable.`
    : `The startup profile could not be sent at the last start: “${result.profileName}”. Press Apply zones below, or check the controller cable.`;
}

/** Payload-JSON equality between staged zones and a stored profile. */
export function stagedEqualsProfile(zones: RgbZonesState, profile: Pick<RgbStoredProfile, 'zones'>): boolean {
  return JSON.stringify(rgbZonesPayload(zones)) === JSON.stringify(rgbZonesPayload(profile.zones));
}

export type RgbStartupDecision =
  | { action: 'send-static'; profile: RgbStoredProfile }
  | { action: 'play-effect'; profile: RgbStoredProfile }
  | { action: 'skip'; reason: 'unavailable' | 'no-board' | 'no-startup' | 'missing' };

/**
 * Boot decision (user override): an effect-armed startup profile with
 * at least one target STREAMS at startup; static-armed (or zero-target
 * effect-armed) profiles are sent once as static zones. Board matching
 * uses the exact matrix (only the Intel LE row can ever apply).
 */
export function rgbStartupDecision(input: {
  devices: ReadonlyArray<{ pciDeviceId?: unknown; pciSubsysVendorId?: unknown; pciSubsysId?: unknown }>;
  list: RgbProfileListData | null | undefined;
}): RgbStartupDecision {
  const list = input.list;
  if (!list || list.available !== true) return { action: 'skip', reason: 'unavailable' };
  const hasLeBoard = input.devices.some((device) => {
    const board: RgbBoard | null = rgbBoardFor(device);
    return board?.controls === 'native';
  });
  if (!hasLeBoard) return { action: 'skip', reason: 'no-board' };
  const startupId = list.startupRgbProfileId;
  if (!startupId) return { action: 'skip', reason: 'no-startup' };
  const profile = list.profiles.find((candidate) => candidate.id === startupId);
  if (!profile) return { action: 'skip', reason: 'missing' };
  if (profile.effectArmed !== 'static' && profile.effect.targets.length > 0) {
    return { action: 'play-effect', profile };
  }
  return { action: 'send-static', profile };
}