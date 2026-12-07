/**
 * Keyboard map (pure, testable).
 *
 * Keys (Windows + macOS via Ctrl/Cmd):
 *   F11 / Ctrl+Cmd+F? -> app fullscreen toggle
 *   Esc            -> close dialog, exit tile fullscreen, exit immersive, exit app
 *                     fullscreen, return to Live (in that order)
 *   Ctrl/Cmd+1..4  -> grid 1/4/9/16
 *   1..9           -> focus tile slot 0..8 (16-up focuses the first nine by keyboard;
 *                     Tab reaches the rest — no keyboard trap)
 *   Ctrl/Cmd + =/+ -> zoom in (clamped 80..140)
 *   Ctrl/Cmd + -   -> zoom out
 *   Ctrl/Cmd + 0   -> reset zoom
 *   Ctrl/Cmd + ,   -> settings
 *   H              -> immersive mode
 *   ?              -> shortcut help
 *
 * Text inputs are never hijacked: when the event target is editable only Escape is
 * handled (to close dialogs), everything else is left to the field.
 */

import type { GridSize } from "../ipc/types";

export type ShortcutAction =
  | { type: "grid"; grid: GridSize }
  | { type: "focus"; index: number }
  | { type: "fullscreen" }
  | { type: "escape" }
  | { type: "zoom"; delta: 10 | -10 }
  | { type: "zoom_reset" }
  | { type: "settings" }
  | { type: "immersive" }
  | { type: "help" };

const GRID_KEYS: Record<string, GridSize> = {
  "1": "one",
  "2": "four",
  "3": "nine",
  "4": "sixteen",
};

export function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName.toLowerCase();
  if (tag === "input" || tag === "textarea" || tag === "select") return true;
  return target.isContentEditable === true;
}

/** Maps a keydown event to an app action, or `null` when the key is not ours. */
export function resolveShortcut(event: KeyboardEvent): ShortcutAction | null {
  const key = event.key;
  const modifier = event.ctrlKey || event.metaKey;
  const editable = isEditableTarget(event.target);

  if (key === "Escape") return { type: "escape" };
  if (editable) return null;

  if (key === "F11") return { type: "fullscreen" };

  if (modifier && !event.altKey) {
    const grid = GRID_KEYS[key];
    if (grid) return { type: "grid", grid };
    if (key === "=" || key === "+") return { type: "zoom", delta: 10 };
    if (key === "-" || key === "_") return { type: "zoom", delta: -10 };
    if (key === "0") return { type: "zoom_reset" };
    if (key === ",") return { type: "settings" };
    return null;
  }

  if (event.altKey || event.shiftKey) {
    if (key === "?" && event.shiftKey) return { type: "help" };
    return null;
  }

  if (/^[1-9]$/.test(key)) return { type: "focus", index: Number(key) - 1 };
  if (key === "h" || key === "H") return { type: "immersive" };
  if (key === "?") return { type: "help" };
  return null;
}

/** Focuses the tile with the given slot index, if it exists in the DOM. */
export function focusTile(index: number): boolean {
  const element = document.querySelector<HTMLElement>(`[data-testid="tile-${index}"]`);
  if (!element) return false;
  element.focus();
  return true;
}
