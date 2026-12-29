// Shared recording player transport used by the Recording page clip player
// and the share-dialog clip preview. Both surfaces previously re-implemented
// the same seek bar, time pair, play/mute/volume controls, speed popover and
// fullscreen toggle; this module owns that shared behaviour once.
//
// Intentional unification: formatTime is hours-aware (the Recording page
// behaviour). A share-dialog preview longer than one hour now reads
// "1:05:00" instead of the old minutes-only "65:00". All other behaviour is
// preserved per surface through the options and hooks below; editor-range
// boundary logic stays in the Recording page via the timeline hooks.
import { el } from '../dom.ts';

export const RECORDING_PLAYBACK_SPEED_PRESETS = [0.25, 0.5, 0.75, 1, 1.25, 1.5, 2];
export const PLAYBACK_SPEED_MIN = 0.1;
export const PLAYBACK_SPEED_MAX = 4;

export function clampPlaybackSpeed(rate: number): number {
  return Math.min(PLAYBACK_SPEED_MAX, Math.max(PLAYBACK_SPEED_MIN, rate));
}

/** Hours-aware clock label: "m:ss" under an hour, "h:mm:ss" at or past it. */
export function formatTime(seconds: number): string {
  const safe = Number.isFinite(seconds) && seconds >= 0 ? Math.floor(seconds) : 0;
  const hours = Math.floor(safe / 3600);
  const minutes = Math.floor((safe % 3600) / 60);
  const remainder = safe % 60;
  return hours > 0
    ? `${hours}:${String(minutes).padStart(2, '0')}:${String(remainder).padStart(2, '0')}`
    : `${minutes}:${String(remainder).padStart(2, '0')}`;
}

export function playbackSpeedLabel(rate: number): string {
  if (Math.abs(rate - 1) < 0.001) return 'Normal';
  return `${Number(rate.toFixed(2))}x`;
}

export function playerIconButton(
  label: string,
  icon: string,
  onClick: () => void,
  className = '',
  options: { extraClassName?: string; preventDefaultClick?: boolean } = {},
): HTMLButtonElement {
  const classes = ['recording-player-icon-button', options.extraClassName ?? '', className]
    .filter(Boolean)
    .join(' ');
  return el('button', {
    class: classes,
    type: 'button',
    title: label,
    'aria-label': label,
    onClick: options.preventDefaultClick
      ? (event: Event) => { event.preventDefault(); onClick(); }
      : onClick,
  }, [el('span', { class: `recording-player-icon recording-player-icon-${icon}`, 'aria-hidden': 'true' })]) as HTMLButtonElement;
}

export type RecordingPlayerTransportOptions = {
  src: string;
  /** Element the video + overlay are appended to; a stage div is created when omitted. */
  stage?: HTMLElement;
  stageClassName?: string;
  videoClassName?: string;
  seekClassName?: string;
  seekAriaLabel?: string;
  timeClassName?: string;
  volumeClassName?: string;
  volumeAriaLabel?: string;
  /** Extra class appended to every icon button (share dialog buttons). */
  iconButtonClassName?: string;
  playButtonClassName?: string;
  muteButtonClassName?: string;
  fullscreenButtonClassName?: string;
  speedButtonClassName?: string;
  preventDefaultButtonClick?: boolean;
  speedPopoverClassName?: string;
  speedPopoverAriaLabel?: string;
  overlayClassName?: string;
  controlsClassName?: string;
  /** Element fullscreen is requested on; defaults to the stage. */
  fullscreenTarget?: HTMLElement;
  /** Clicks outside the speed control on this element close its popover; defaults to the stage. */
  dismissTarget?: HTMLElement;
  /** Page-only custom speed input row (with focus on open); omitted by the share dialog. */
  customSpeed?: boolean;
  /** Extra controls placed after the spacer, before the speed control (page brand link). */
  beforeSpeedControls?: Node[];
  /** Called on play/pause/ended before the play button refreshes. */
  onPlayState?: (playing: boolean, video: HTMLVideoElement) => void;
  /** Called at the start of every timeline refresh, before labels update. */
  onBeforeTimeline?: (video: HTMLVideoElement) => void;
  /** Called at the end of every timeline refresh, after labels update. */
  onTimeline?: (video: HTMLVideoElement) => void;
  /** Maps a seek control value to the millisecond target; return void for the default ratio seek. */
  onTimelineSeek?: (controlValue: number, durationMs: number, video: HTMLVideoElement) => number | void;
};

export type RecordingPlayerTransport = {
  stage: HTMLElement;
  video: HTMLVideoElement;
  seek: HTMLInputElement;
  elapsed: HTMLElement;
  duration: HTMLElement;
  playButton: HTMLButtonElement;
  muteButton: HTMLButtonElement;
  volume: HTMLInputElement;
  speedButton: HTMLButtonElement;
  speedPopover: HTMLDivElement;
  speedControl: HTMLElement;
  fullscreenButton: HTMLButtonElement;
  setPlaybackRate: (rate: number, close?: boolean) => void;
  updateTimeline: () => void;
  updatePlayButton: () => void;
  updateMuteButton: () => void;
};

export function buildRecordingPlayerTransport(options: RecordingPlayerTransportOptions): RecordingPlayerTransport {
  const stage = options.stage ?? el('div', { class: options.stageClassName ?? '' });
  const fullscreenTarget = options.fullscreenTarget ?? stage;
  const dismissTarget = options.dismissTarget ?? stage;
  const iconOptions = {
    extraClassName: options.iconButtonClassName,
    preventDefaultClick: options.preventDefaultButtonClick === true,
  };
  const video = el('video', {
    class: options.videoClassName ?? '',
    src: options.src,
    preload: 'metadata',
    playsinline: true,
  }) as HTMLVideoElement;
  const seek = el('input', {
    class: options.seekClassName ?? 'recording-player-seek',
    type: 'range',
    min: 0,
    max: 1000,
    step: 1,
    value: 0,
    'aria-label': options.seekAriaLabel ?? 'Seek clip',
  }) as HTMLInputElement;
  const timeClass = options.timeClassName ?? 'recording-player-time';
  const elapsed = el('span', { class: timeClass, text: '0:00' });
  const duration = el('span', { class: timeClass, text: '0:00' });

  let playbackRate = 1;
  let speedButton: HTMLButtonElement | null = null;
  let speedCustomInput: HTMLInputElement | null = null;
  const speedPopover = el('div', {
    class: options.speedPopoverClassName ?? 'recording-player-speed-popover',
    hidden: true,
    role: 'dialog',
    'aria-label': options.speedPopoverAriaLabel ?? 'Playback speed',
  }) as HTMLDivElement;
  if (options.customSpeed) {
    speedCustomInput = el('input', {
      class: 'recording-player-speed-input',
      type: 'number',
      min: PLAYBACK_SPEED_MIN,
      max: PLAYBACK_SPEED_MAX,
      step: 0.05,
      value: '1.0',
      'aria-label': 'Custom playback speed',
    }) as HTMLInputElement;
  }
  const updateSpeedMenu = () => {
    for (const option of speedPopover.querySelectorAll<HTMLButtonElement>('[data-playback-rate]')) {
      const rate = Number(option.dataset.playbackRate);
      const active = Math.abs(rate - playbackRate) < 0.001;
      option.classList.toggle('active', active);
      option.setAttribute('aria-pressed', String(active));
      const check = option.querySelector('.recording-player-speed-check');
      if (check) check.textContent = active ? '\u2713' : '';
    }
    if (speedCustomInput) {
      speedCustomInput.value = playbackRate.toFixed(2).replace(/0+$/, '').replace(/\.$/, '.0');
    }
    if (speedButton) {
      speedButton.title = `Playback speed: ${playbackSpeedLabel(playbackRate)}`;
      speedButton.setAttribute('aria-label', `Playback speed: ${playbackSpeedLabel(playbackRate)}`);
    }
  };
  const setPlaybackRate = (rate: number, close = true) => {
    if (!Number.isFinite(rate)) return;
    playbackRate = clampPlaybackSpeed(rate);
    video.playbackRate = playbackRate;
    updateSpeedMenu();
    if (close) speedPopover.hidden = true;
  };
  const presetOptions = RECORDING_PLAYBACK_SPEED_PRESETS.map((rate) => el('button', {
    class: 'recording-player-speed-option',
    type: 'button',
    dataset: { playbackRate: String(rate) },
    'aria-pressed': 'false',
    onClick: () => setPlaybackRate(rate),
  }, [
    el('span', { text: playbackSpeedLabel(rate) }),
    el('span', { class: 'recording-player-speed-check', 'aria-hidden': 'true' }),
  ]));
  speedPopover.append(
    el('div', { class: 'recording-player-speed-heading', text: 'PLAYBACK SPEED' }),
    el('div', { class: 'recording-player-speed-divider' }),
    ...presetOptions,
  );
  if (speedCustomInput) {
    speedPopover.append(
      el('div', { class: 'recording-player-speed-divider' }),
      el('div', { class: 'recording-player-speed-custom' }, [
        el('span', { text: 'Custom:' }),
        speedCustomInput,
        el('button', {
          class: 'recording-player-speed-apply',
          type: 'button',
          text: 'Apply',
          onClick: () => setPlaybackRate(Number(speedCustomInput?.value)),
        }),
      ]),
    );
  }

  const togglePlay = () => {
    if (video.paused) void video.play().catch(() => {});
    else video.pause();
  };
  const playButton = playerIconButton('Play', 'play', togglePlay, options.playButtonClassName ?? '', iconOptions);
  const updatePlayButton = () => {
    playButton.title = video.paused ? 'Play' : 'Pause';
    playButton.setAttribute('aria-label', video.paused ? 'Play' : 'Pause');
    const icon = playButton.querySelector('.recording-player-icon');
    if (icon) icon.className = `recording-player-icon recording-player-icon-${video.paused ? 'play' : 'pause'}`;
  };
  const updateTimeline = () => {
    options.onBeforeTimeline?.(video);
    elapsed.textContent = formatTime(video.currentTime);
    duration.textContent = formatTime(video.duration);
    const progress = video.duration > 0 ? Math.min(1, Math.max(0, video.currentTime / video.duration)) : 0;
    seek.value = String(Math.round(progress * 1000));
    seek.style.setProperty('--progress', `${progress * 100}%`);
    options.onTimeline?.(video);
  };
  seek.addEventListener('input', () => {
    if (video.duration > 0) {
      const value = Number(seek.value);
      const durationMs = video.duration * 1000;
      const hooked = options.onTimelineSeek?.(value, durationMs, video);
      const targetMs = typeof hooked === 'number' ? hooked : (value / 1000) * durationMs;
      video.currentTime = targetMs / 1000;
      updateTimeline();
    }
  });

  const muteButton = playerIconButton('Mute', 'volume', () => {
    video.muted = !video.muted;
    updateMuteButton();
  }, options.muteButtonClassName ?? '', iconOptions);
  const updateMuteButton = () => {
    const muted = video.muted || video.volume === 0;
    muteButton.title = muted ? 'Unmute' : 'Mute';
    muteButton.setAttribute('aria-label', muteButton.title);
    const icon = muteButton.querySelector('.recording-player-icon');
    if (icon) icon.className = `recording-player-icon recording-player-icon-${muted ? 'muted' : 'volume'}`;
  };
  const volume = el('input', {
    class: options.volumeClassName ?? 'recording-player-volume',
    type: 'range',
    min: 0,
    max: 1,
    step: 0.01,
    value: 1,
    'aria-label': options.volumeAriaLabel ?? 'Clip volume',
  }) as HTMLInputElement;
  volume.addEventListener('input', () => {
    video.volume = Number(volume.value);
    video.muted = video.volume === 0;
    updateMuteButton();
  });

  const fullscreenButton = playerIconButton('Fullscreen', 'fullscreen', () => {
    if (document.fullscreenElement === fullscreenTarget) void document.exitFullscreen?.();
    else void (fullscreenTarget as HTMLElement & { requestFullscreen?: () => Promise<void> }).requestFullscreen?.();
  }, options.fullscreenButtonClassName ?? '', iconOptions);
  speedButton = playerIconButton('Playback speed: Normal', 'settings', () => {
    speedPopover.hidden = !speedPopover.hidden;
    if (!speedPopover.hidden) speedCustomInput?.focus();
  }, options.speedButtonClassName ?? '', iconOptions);
  const speedControl = el('div', { class: 'recording-player-speed-control' }, [speedButton, speedPopover]);

  video.addEventListener('loadedmetadata', updateTimeline);
  video.addEventListener('timeupdate', updateTimeline);
  video.addEventListener('play', () => {
    options.onPlayState?.(true, video);
    updatePlayButton();
  });
  video.addEventListener('pause', () => {
    options.onPlayState?.(false, video);
    updatePlayButton();
  });
  video.addEventListener('ended', () => {
    options.onPlayState?.(false, video);
    updatePlayButton();
  });
  video.addEventListener('volumechange', updateMuteButton);
  video.addEventListener('click', togglePlay);
  dismissTarget.addEventListener('click', (event) => {
    const target = event.target as Node | null;
    if (target && !speedControl.contains(target)) speedPopover.hidden = true;
  });

  stage.append(video, el('div', { class: options.overlayClassName ?? 'recording-player-overlay' }, [
    el('div', { class: 'recording-player-progress' }, [seek]),
    el('div', { class: options.controlsClassName ?? 'recording-player-controls' }, [
      playButton,
      muteButton,
      volume,
      el('div', { class: 'recording-player-time-pair' }, [elapsed, el('span', { text: '/' }), duration]),
      el('span', { class: 'recording-player-controls-spacer' }),
      ...(options.beforeSpeedControls ?? []),
      speedControl,
      fullscreenButton,
    ]),
  ]));
  updatePlayButton();
  updateMuteButton();
  setPlaybackRate(1, false);

  return {
    stage,
    video,
    seek,
    elapsed,
    duration,
    playButton,
    muteButton,
    volume,
    speedButton,
    speedPopover,
    speedControl,
    fullscreenButton,
    setPlaybackRate,
    updateTimeline,
    updatePlayButton,
    updateMuteButton,
  };
}
