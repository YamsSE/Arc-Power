// Arc Power panel presentation (pure resolver + a DOM applier).
//
// The live overlay window and the Overlay Editor preview both resolve their
// colours, background, theme and scale through this module. The panel content
// comes from arcpower-panel.ts; this file is the matching visual state, so a
// preview cannot show different colours or background than the live panel.

import {
  OVERLAY_BG_COLOR_DEFAULT,
  clampOverlayBgOpacity,
  clampOverlayScale,
  isValidOverlayColor,
  isValidOverlayPosition,
  type OverlayTemperatureUnit,
} from './overlay.ts';
import type { OverlayPosition } from '../types.ts';

export interface ArcPowerVisualSettings {
  color: unknown;
  labelColor: unknown;
  valueColor: unknown;
  theme: unknown;
  backgroundEnabled: boolean;
  backgroundColor: unknown;
  backgroundOpacity: unknown;
  scale: unknown;
  position: unknown;
  temperatureUnit: OverlayTemperatureUnit;
}

export interface ArcPowerPresentation {
  color: string;
  labelColor: string;
  valueColor: string;
  theme: 'classic' | 'arc';
  backgroundEnabled: boolean;
  backgroundColor: string;
  backgroundOpacity: number;
  scale: number;
  position: OverlayPosition;
  cssVars: Record<string, string>;
}

/** Resolve every panel-visible visual setting to one normalized presentation. */
export function resolveArcPowerPresentation(input: ArcPowerVisualSettings): ArcPowerPresentation {
  const colorValue = input.color;
  const color = isValidOverlayColor(colorValue) ? colorValue : '#ffffff';
  const labelValue = input.labelColor;
  const labelColor = isValidOverlayColor(labelValue) ? labelValue : color;
  const valueValue = input.valueColor;
  const valueColor = isValidOverlayColor(valueValue) ? valueValue : color;
  // Classic is the stock presentation. A persisted 'arc' is ignored at read
  // time (no rewrite), so both hosts render the same stock surface.
  const theme: 'classic' | 'arc' = 'classic';
  // The background enable flag is retired. The box is always drawn; opacity 0
  // is the only way to hide it. A persisted "disabled" state is ignored.
  const backgroundEnabled = true;
  const backgroundValue = input.backgroundColor;
  const backgroundColor = isValidOverlayColor(backgroundValue)
    ? backgroundValue
    : OVERLAY_BG_COLOR_DEFAULT;
  const backgroundOpacity = clampOverlayBgOpacity(input.backgroundOpacity);
  const scale = clampOverlayScale(input.scale);
  const positionValue = input.position;
  const position: OverlayPosition = isValidOverlayPosition(positionValue) ? positionValue : 'top-left';
  return {
    color,
    labelColor,
    valueColor,
    theme,
    backgroundEnabled,
    backgroundColor,
    backgroundOpacity,
    scale,
    position,
    cssVars: {
      '--overlay-color': color,
      '--overlay-label-color': labelColor,
      '--overlay-value-color': valueColor,
      '--arcpower-accent': color,
      '--arcpower-bg': backgroundColor,
      '--arcpower-bg-opacity': `${Math.round(backgroundOpacity * 100)}%`,
    },
  };
}

