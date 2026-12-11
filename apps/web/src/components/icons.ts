/**
 * Icon path data (local-only inline SVGs; no icon font, no remote asset).
 * Decorative only — the accessible name lives on the control that uses the icon.
 */

export type IconName =
  | "camera"
  | "refresh"
  | "plus"
  | "minus"
  | "close"
  | "expand"
  | "shrink"
  | "play"
  | "stop"
  | "retry"
  | "ptz"
  | "lens"
  | "sd"
  | "snapshot"
  | "recording"
  | "settings"
  | "info"
  | "warning"
  | "check"
  | "chevron-down"
  | "grid"
  | "monitor"
  | "shield"
  | "folder"
  | "key"
  | "globe"
  | "eye"
  | "user"
  | "logout"
  | "focus"
  | "mute"
  | "unmute"
  | "grip"
  | "engine";

export const ICON_PATHS: Record<IconName, string[]> = {
  camera: [
    "M4 8.5A2.5 2.5 0 0 1 6.5 6h6A2.5 2.5 0 0 1 15 8.5v7A2.5 2.5 0 0 1 12.5 18h-6A2.5 2.5 0 0 1 4 15.5z",
    "M15 10.2l4.2-2.3a.7.7 0 0 1 1 .6v7a.7.7 0 0 1-1 .6L15 13.8z",
  ],
  refresh: ["M20 11a8 8 0 1 0-2.3 5.7", "M20 4v6h-6"],
  plus: ["M12 5v14", "M5 12h14"],
  minus: ["M5 12h14"],
  close: ["M6 6l12 12", "M18 6L6 18"],
  expand: ["M9 4H4v5", "M15 4h5v5", "M15 20h5v-5", "M9 20H4v-5"],
  shrink: ["M4 9h5V4", "M20 9h-5V4", "M20 15h-5v5", "M4 15h5v5"],
  play: ["M8 5l11 7-11 7z"],
  stop: ["M7 7h10v10H7z"],
  retry: ["M4 12a8 8 0 1 1 2.3 5.7", "M4 20v-6h6"],
  ptz: [
    "M12 3v18",
    "M3 12h18",
    "M9 6l3-3 3 3",
    "M9 18l3 3 3-3",
    "M6 9l-3 3 3 3",
    "M18 9l3 3-3 3",
  ],
  lens: ["M9 12a5 5 0 1 0 10 0a5 5 0 1 0-10 0", "M4.5 10a5 5 0 1 0 10 0a5 5 0 1 0-10 0"],
  sd: ["M6 3h9l3 3v15H6z", "M9 7v3", "M12 7v3", "M15 7v3"],
  snapshot: [
    "M4 8.5A2.5 2.5 0 0 1 6.5 6H9l1.2-2h3.6L15 6h2.5A2.5 2.5 0 0 1 20 8.5v8A2.5 2.5 0 0 1 17.5 19h-11A2.5 2.5 0 0 1 4 16.5z",
    "M9 12.5a3 3 0 1 0 6 0a3 3 0 1 0-6 0",
  ],
  recording: ["M12 3a9 9 0 1 0 0 18a9 9 0 1 0 0-18", "M12 8a4 4 0 1 0 0 8a4 4 0 1 0 0-8"],
  settings: [
    "M12 8a4 4 0 1 0 0 8a4 4 0 1 0 0-8",
    "M12 2v3",
    "M12 19v3",
    "M2 12h3",
    "M19 12h3",
    "M4.9 4.9l2.1 2.1",
    "M17 17l2.1 2.1",
    "M19.1 4.9L17 7",
    "M7 17l-2.1 2.1",
  ],
  info: ["M12 3a9 9 0 1 0 0 18a9 9 0 1 0 0-18", "M12 11v6", "M12 7.5v.5"],
  warning: ["M12 3L2.5 20h19z", "M12 9v5", "M12 17v.5"],
  check: ["M4 12.5l5 5L20 6.5"],
  "chevron-down": ["M6 9l6 6 6-6"],
  grid: ["M4 4h7v7H4z", "M13 4h7v7h-7z", "M4 13h7v7H4z", "M13 13h7v7h-7z"],
  monitor: ["M3 5h18v11H3z", "M9 20h6", "M12 16v4"],
  shield: ["M12 3l8 3v6c0 5-3.4 8.2-8 9-4.6-.8-8-4-8-9V6z"],
  // C25: drag-handle affordance (six dots, like a reorder grip).
  grip: ["M9 6h.01", "M15 6h.01", "M9 12h.01", "M15 12h.01", "M9 18h.01", "M15 18h.01"],
  folder: ["M3 6h6l2 2h10v11H3z"],
  key: ["M14 12a5 5 0 1 1-3.4-4.7", "M14 12h8", "M18 12v3", "M21 12v2"],
  globe: [
    "M12 3a9 9 0 1 0 0 18a9 9 0 1 0 0-18",
    "M3 12h18",
    "M12 3c3 3 3 15 0 18",
    "M12 3c-3 3-3 15 0 18",
  ],
  eye: ["M2 12s4-6 10-6 10 6 10 6-4 6-10 6-10-6-10-6", "M12 9a3 3 0 1 0 0 6a3 3 0 1 0 0-6"],
  user: ["M12 3a4 4 0 1 0 0 8a4 4 0 1 0 0-8", "M4 21c0-4 4-6 8-6s8 2 8 6"],
  logout: ["M9 4H5v16h4", "M15 8l4 4-4 4", "M19 12H9"],
  focus: ["M4 9V4h5", "M20 9V4h-5", "M4 15v5h5", "M20 15v5h-5", "M9 12h6"],
  mute: ["M4 9h3l4-4v14l-4-4H4z", "M16 9l4 6", "M20 9l-4 6"],
  unmute: ["M4 9h3l4-4v14l-4-4H4z", "M15 8a5 5 0 0 1 0 8", "M18 6a8 8 0 0 1 0 12"],
  engine: ["M5 8h10v8H5z", "M15 10h3l2 2v2l-2 2h-3", "M8 5v3", "M12 5v3", "M8 16v3", "M12 16v3"],
};
