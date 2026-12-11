<script setup lang="ts">
/**
 * C09b/C20 SD timeline drawer.
 *
 * The drawer renders the recorded runs the core fetched from the engine's capability-gated
 * `/api/xiaomi/timeline` route and asks the core to seek (`sd_seek`) or return to live
 * (`sd_live`). It never talks to the engine itself and never receives a capability token;
 * the renderer only ever has the closed wire shapes in `ipc/types.ts`.
 *
 * C20 scrubbing contract (what a person expects from a DVR):
 *  * while dragging, only a target-time preview follows the thumb — **no request is sent**;
 *  * releasing sends exactly one seek and shows a visible "seeking" state until the engine
 *    accepted it and the replacement picture arrived; the slider is locked no longer than
 *    that;
 *  * a playhead sits at the accepted position and advances at 1x on a monotonic clock,
 *    re-anchored when a confirmed seek position is published (after the replacement picture is
 *    promoted, or after the status confirms playback) and stopped outside playback;
 *  * clicking the track seeks there when a recording covers it, otherwise jumps to the next
 *    recording's start and says so; clicking a segment still seeks to its start;
 *  * keyboard: ←/→ 10 s, Shift+←/→ 60 s, Home/End first/last recording. Held keys
 *    preview their steps and send one seek on release.
 *
 * Honest limits (kept in the copy, not only in code):
 * * The position shown as confirmed is the engine-acknowledged `fileStartMs + offsetMs`,
 *   never the requested slider value; it is withheld until the swap or a status query proves
 *   the picture/playback.
 * * 1x is the delivered speed; 4x/16x are shown as deferred until a real camera proves the
 *   MISS-side semantics, and no acknowledgement is presented as proof they took effect.
 * * Closing returns the stream to live first. If that fails the drawer stays open with a
 *   retryable error instead of pretending the camera is live again.
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";

import Icon from "./Icon.vue";
import { useAppStore } from "../stores/context";
import type { MessageKey } from "../i18n/locales";

const store = useAppStore();
const sd = computed(() => store.state.sd);
/** Whether the grid is in single-tile focus (the drawer then docks to the right edge). */
const focusMode = computed(() => store.state.tileFullscreenSlot !== null);
const root = ref<HTMLElement | null>(null);
const track = ref<HTMLElement | null>(null);
/** The drag/preview position (never the engine-acknowledged one). */
const previewMs = ref<number | null>(null);
/** True while the user drags the slider or steps with the keyboard. */
const dragging = ref(false);
const pressedSeekKeys = new Set<string>();
/** A short note when a track click landed outside every recording. */
const trackNote = ref<MessageKey | null>(null);
const selectedDay = ref<string>("");

const pad = (value: number): string => String(value).padStart(2, "0");

/** Local calendar day of an instant; the engine renders its `days` in host-local time. */
function dayKey(ms: number): string {
  const date = new Date(ms);
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

function formatClock(ms: number): string {
  const date = new Date(ms);
  return `${date.toLocaleDateString()} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

/** `HH:MM:SS` for the status line, the target preview and the ruler ticks. */
function formatTime(ms: number): string {
  const date = new Date(ms);
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

// The engine's day list is the only source of truth for which buttons exist.
watch(
  () => sd.value.days,
  (days) => {
    if (!days.includes(selectedDay.value)) selectedDay.value = days[0] ?? "";
  },
  { immediate: true },
);

/** Runs overlapping the selected day (a run may cross midnight). */
const daySegments = computed(() => {
  const segments = sd.value.segments;
  if (!selectedDay.value) return segments;
  return segments.filter(
    (segment) =>
      dayKey(segment.startMs) === selectedDay.value ||
      dayKey(Math.max(segment.startMs, segment.endMs - 1)) === selectedDay.value,
  );
});

const firstMs = computed(() => daySegments.value[0]?.startMs ?? 0);
const lastMs = computed(() =>
  daySegments.value.reduce((end, segment) => Math.max(end, segment.endMs), 0),
);

/** Whole-second snap: the engine rejects sub-second seeks (C09B-R05). */
function wholeSeconds(ms: number): number {
  return Math.floor(ms / 1000) * 1000;
}

function clampToRange(ms: number): number {
  if (lastMs.value <= firstMs.value) return wholeSeconds(ms);
  return Math.min(lastMs.value, Math.max(firstMs.value, wholeSeconds(ms)));
}

/** 0..100 position of an instant inside the selected day's recorded extent. */
function percentOf(ms: number): number {
  const span = Math.max(1, lastMs.value - firstMs.value);
  return Math.min(100, Math.max(0, ((ms - firstMs.value) / span) * 100));
}

// A new timeline/day must not leave the slider/preview outside its own range.
watch(
  [firstMs, lastMs],
  ([first, last]) => {
    if (first === 0 && last === 0) {
      previewMs.value = null;
      return;
    }
    if (previewMs.value === null || previewMs.value < first || previewMs.value > last) {
      previewMs.value = first;
    }
  },
  { immediate: true },
);

/** Follow the engine-accepted position while the user is not dragging. */
watch(
  () => sd.value.positionMs,
  (position) => {
    if (dragging.value) return;
    if (position !== null && daySegments.value.length > 0) previewMs.value = position;
  },
);

const previewPercent = computed(() =>
  previewMs.value === null ? 0 : percentOf(previewMs.value),
);

/** Width of one timeline run relative to the selected day (min 2% so tiny runs stay visible). */
function barWidth(startMs: number, endMs: number): string {
  const span = Math.max(1, lastMs.value - firstMs.value);
  return `${Math.max(2, ((endMs - startMs) / span) * 100)}%`;
}

function barOffset(startMs: number): string {
  const span = Math.max(1, lastMs.value - firstMs.value);
  return `${Math.max(0, ((startMs - firstMs.value) / span) * 100)}%`;
}

/** Hour ticks across the selected day's recorded extent (bounded: one per hour, max 25). */
const hourTicks = computed(() => {
  const first = firstMs.value;
  const last = lastMs.value;
  if (!first || !last || last <= first) return [];
  const ticks: Array<{ ms: number; left: string; label: string }> = [];
  const firstHour = Math.ceil(first / 3_600_000) * 3_600_000;
  for (let ms = firstHour; ms <= last && ticks.length < 25; ms += 3_600_000) {
    ticks.push({ ms, left: `${percentOf(ms)}%`, label: pad(new Date(ms).getHours()) });
  }
  return ticks;
});

// ------------------------------------------------------------------ playhead

/**
 * The playhead advances at 1x from the accepted position on a **monotonic** clock
 * (`performance.now()`), so a wall-clock jump or NTP step cannot make it leap. It is
 * re-anchored by every accepted position (`sd.positionMs`), including a seek acknowledgement,
 * and only runs while the tile is in SD playback.
 */
const playheadMs = ref<number | null>(null);
let playheadAnchor: { base: number; at: number } | null = null;
let playheadTimer: ReturnType<typeof setInterval> | null = null;

function anchorPlayhead(): void {
  const position = sd.value.positionMs;
  if (position === null) {
    playheadAnchor = null;
    playheadMs.value = null;
    return;
  }
  playheadAnchor = { base: position, at: performance.now() };
  playheadMs.value = position;
}

function stopPlayheadTimer(): void {
  if (playheadTimer !== null) {
    clearInterval(playheadTimer);
    playheadTimer = null;
  }
}

function syncPlayhead(): void {
  // Playback = an accepted recorded position and the drawer still owns the stream. Outside
  // playback (before a seek, after a failed return-to-live swap, or once returning to live) the
  // playhead must be removed and must not advance — it can never contradict the engine state.
  const active = sd.value.positionMs !== null && sd.value.needsLive && !sd.value.closing;
  if (!active) {
    playheadAnchor = null;
    playheadMs.value = null;
    stopPlayheadTimer();
    return;
  }
  anchorPlayhead();
  if (playheadTimer === null) {
    playheadTimer = setInterval(() => {
      if (!playheadAnchor) return;
      playheadMs.value = playheadAnchor.base + (performance.now() - playheadAnchor.at);
    }, 250);
  }
}

watch(
  () => [sd.value.positionMs, sd.value.needsLive, sd.value.closing] as const,
  syncPlayhead,
  { immediate: true },
);

const playheadPercent = computed(() =>
  playheadMs.value === null ? 0 : percentOf(playheadMs.value),
);

// ------------------------------------------------------------------ seeking

/** One accepted-seek path: snap, mark the preview, then the store does seek + replacement. */
async function seekTo(timestampMs: number): Promise<void> {
  if (sd.value.seeking || sd.value.closing) {
    // A replacement is in flight; the store turns this into `sd.busy` for the user.
    return;
  }
  const target = clampToRange(timestampMs);
  pressedSeekKeys.clear();
  previewMs.value = target;
  dragging.value = false;
  await store.sdSeek(target);
}

/** Pointer drag: `input` only previews (no request at all). */
function onSliderInput(event: Event): void {
  const value = Number((event.target as HTMLInputElement).value);
  if (Number.isFinite(value)) {
    pressedSeekKeys.clear();
    previewMs.value = value;
    dragging.value = true;
  }
}

/** Pointer release: exactly one seek request, then the visible seeking state. */
function onSliderCommit(): void {
  if (previewMs.value === null) return;
  const target = previewMs.value;
  dragging.value = false;
  void seekTo(target);
}

// ------------------------------------------------------------------ keyboard

function cancelKeyboardPreview(): void {
  if (pressedSeekKeys.size === 0) return;
  pressedSeekKeys.clear();
  dragging.value = false;
  const position = sd.value.positionMs;
  const insideDay = position !== null && position >= firstMs.value && position <= lastMs.value;
  previewMs.value = daySegments.value.length === 0 ? null : insideDay ? position : firstMs.value;
}

watch(selectedDay, cancelKeyboardPreview);

/** ←/→ 10 s, Shift 60 s, Home/End first/last recording. Never sends a request per repeat. */
function onSliderKeydown(event: KeyboardEvent): void {
  if (sd.value.seeking || sd.value.closing) return;
  const base = previewMs.value ?? sd.value.positionMs ?? firstMs.value;
  let target: number | null = null;
  switch (event.key) {
    case "ArrowLeft":
      target = base - (event.shiftKey ? 60_000 : 10_000);
      break;
    case "ArrowRight":
      target = base + (event.shiftKey ? 60_000 : 10_000);
      break;
    case "Home":
      target = daySegments.value[0]?.startMs ?? base;
      break;
    case "End":
      target = daySegments.value[daySegments.value.length - 1]?.startMs ?? base;
      break;
    default:
      return;
  }
  event.preventDefault();
  previewMs.value = clampToRange(target);
  dragging.value = true;
  pressedSeekKeys.add(event.key);
}

function onSliderKeyup(event: KeyboardEvent): void {
  if (pressedSeekKeys.delete(event.key) && pressedSeekKeys.size === 0) onSliderCommit();
}

// ------------------------------------------------------------------ track

/** Whether an instant is inside one of the selected day's recorded runs. */
function segmentAt(ms: number): { startMs: number; endMs: number } | null {
  return (
    daySegments.value.find((segment) => ms >= segment.startMs && ms < segment.endMs) ?? null
  );
}

/**
 * Click on the track background: seek inside a recording; outside every run, jump to the
 * next run's start and say so (a DVR does not silently do nothing).
 */
function onTrackClick(event: MouseEvent): void {
  const element = track.value;
  if (!element || daySegments.value.length === 0 || sd.value.seeking || sd.value.closing) return;
  const box = element.getBoundingClientRect();
  if (box.width <= 0) return;
  const ratio = Math.min(1, Math.max(0, (event.clientX - box.left) / box.width));
  const target = wholeSeconds(firstMs.value + ratio * (lastMs.value - firstMs.value));
  trackNote.value = null;
  if (segmentAt(target)) {
    void seekTo(target);
    return;
  }
  const next = daySegments.value.find((segment) => segment.startMs > target);
  if (!next) {
    trackNote.value = "sd.gapNoRecording";
    return;
  }
  trackNote.value = "sd.gapSeek";
  void seekTo(next.startMs);
}

// ------------------------------------------------------------------ state copy

const errorKey = computed(() => sd.value.error ?? "sd.error");
const playing = computed(() => sd.value.needsLive || sd.value.seeking || sd.value.closing);

/** The four clear states: live, playing back from HH:MM:SS, seeking, returning to live. */
const stateLabel = computed(() => {
  // C20-F3: once `sd_live` was acknowledged the stream is live, even while a failed picture
  // swap is being retried — the status must never contradict the engine.
  if (sd.value.closing && sd.value.needsLive) return store.t("sd.state.returning");
  if (sd.value.seeking) return store.t("sd.state.seeking");
  if (sd.value.liveReturned) return store.t("sd.state.live");
  // C24: a null position no longer means "live". After an acknowledged seek whose picture swap
  // failed, the drawer knows either that playback did not start or that it could not confirm
  // the camera's state; both are distinct from live and must not claim a playback time.
  if (sd.value.error === "sd.playbackNotStarted") return store.t("sd.state.playbackNotStarted");
  if (sd.value.error === "sd.playbackUnknown") return store.t("sd.state.playbackUnknown");
  if (sd.value.positionMs !== null) {
    return store.t("sd.state.playing", { time: formatTime(sd.value.positionMs) });
  }
  // C24: a drawer that still needs to unwind the engine to live must not claim live when no
  // playback state was confirmed (for example a C24 classification later overwritten by a
  // failed return-to-live). The unknown state is weaker than any specific diagnosis.
  if (sd.value.needsLive) return store.t("sd.state.playbackUnknown");
  return store.t("sd.state.live");
});

const showPreview = computed(
  () => dragging.value && previewMs.value !== null && lastMs.value > firstMs.value,
);

const previewLabel = computed(() =>
  previewMs.value === null
    ? ""
    : store.t("sd.dragPreview", { time: formatTime(previewMs.value) }),
);

const trackNoteLabel = computed(() => (trackNote.value ? store.t(trackNote.value) : ""));

// Opening the drawer moves keyboard focus into it, so its controls are reachable with Tab
// immediately (the panel is a non-modal dialog above the focused tile). The root itself is
// the first stop; native tab order then visits close → day → track → segments → slider →
// speed → seek → back-to-live.
onMounted(() => {
  root.value?.focus({ preventScroll: true });
});

onBeforeUnmount(stopPlayheadTimer);
</script>

<template>
  <div
    ref="root"
    class="sd-drawer"
    :class="{ 'sd-drawer--focused': focusMode }"
    role="dialog"
    aria-modal="false"
    :aria-label="store.t('sd.title')"
    tabindex="-1"
    data-testid="sd-drawer"
  >
    <header class="sd-drawer__head">
      <div>
        <h3><Icon name="sd" :size="15" /> {{ store.t('sd.title') }}</h3>
        <p class="sd-drawer__stream" data-testid="sd-subtitle">{{ store.t('sd.subtitle') }}</p>
      </div>
      <button
        type="button"
        class="btn btn--icon btn--ghost"
        data-testid="sd-close"
        :aria-label="store.t('sd.close')"
        :title="store.t('sd.close')"
        :disabled="sd.closing"
        @click="store.closeSd()"
      >
        <Icon name="close" :size="14" />
      </button>
    </header>

    <p v-if="sd.phase === 'loading'" class="sd-drawer__hint" data-testid="sd-loading">
      <span class="spinner" aria-hidden="true" /> {{ store.t('sd.loading') }}
    </p>

    <div v-else-if="sd.phase === 'error'" class="sd-drawer__error" data-testid="sd-error">
      <Icon name="warning" :size="14" />
      <span>{{ store.t(errorKey) }}</span>
      <button
        v-if="sd.slot !== null"
        type="button"
        class="btn btn--outline btn--small"
        data-testid="sd-retry"
        @click="store.openSd(sd.slot)"
      >
        {{ store.t('sd.retry') }}
      </button>
    </div>

    <template v-else-if="sd.phase === 'ready'">
      <div v-if="sd.days.length" class="sd-drawer__days">
        <label class="sd-drawer__label" for="sd-day">{{ store.t('sd.day') }}</label>
        <select id="sd-day" v-model="selectedDay" class="sd-drawer__select" data-testid="sd-day">
          <option v-for="day in sd.days" :key="day" :value="day">{{ day }}</option>
        </select>
      </div>

      <p class="sd-drawer__status" data-testid="sd-status" role="status">{{ stateLabel }}</p>

      <p v-if="daySegments.length === 0" class="sd-drawer__hint" data-testid="sd-empty">
        {{ store.t('sd.empty') }}
      </p>

      <template v-else>
        <div class="sd-drawer__time">
          <span>{{ formatClock(firstMs) }}</span>
          <span>{{ formatClock(lastMs) }}</span>
        </div>

        <div class="sd-drawer__ruler" :aria-label="store.t('sd.hourRuler')" data-testid="sd-hour-ruler">
          <span
            v-for="tick in hourTicks"
            :key="tick.ms"
            class="sd-drawer__tick"
            :style="{ left: tick.left }"
            :data-testid="`sd-hour-${tick.label}`"
          >{{ tick.label }}</span>
        </div>

        <div
          ref="track"
          class="sd-drawer__track"
          role="group"
          :aria-label="store.t('sd.title')"
          data-testid="sd-track"
          @click="onTrackClick"
        >
          <button
            v-for="(segment, index) in daySegments"
            :key="`${segment.startMs}-${index}`"
            type="button"
            class="sd-drawer__run"
            :class="{ 'sd-drawer__run--active': segmentAt(sd.positionMs ?? -1) === segment }"
            :style="{
              left: barOffset(segment.startMs),
              width: barWidth(segment.startMs, segment.endMs),
            }"
            :data-testid="`sd-segment-${index}`"
            :title="formatClock(segment.startMs)"
            :aria-label="formatClock(segment.startMs)"
            @click.stop="seekTo(segment.startMs)"
          />
          <span
            v-if="playheadMs !== null"
            class="sd-drawer__playhead"
            :style="{ left: `${playheadPercent}%` }"
            :title="store.t('sd.playhead')"
            :aria-label="store.t('sd.playhead')"
            data-testid="sd-playhead"
          />
        </div>

        <div class="sd-drawer__scrub">
          <label class="sd-drawer__label" for="sd-position">{{ store.t('sd.position') }}</label>
          <div class="sd-drawer__slider-wrap">
            <span
              v-if="showPreview"
              class="sd-drawer__preview"
              :style="{ left: `${previewPercent}%` }"
              data-testid="sd-preview-time"
            >{{ previewLabel }}</span>
            <input
              id="sd-position"
              :value="previewMs ?? firstMs"
              class="sd-drawer__slider"
              type="range"
              :min="firstMs"
              :max="lastMs"
              step="1000"
              data-testid="sd-position"
              :aria-label="store.t('sd.position')"
              :disabled="sd.seeking || sd.closing"
              @input="onSliderInput"
              @change="onSliderCommit"
              @keydown="onSliderKeydown"
              @keyup="onSliderKeyup"
              @blur="cancelKeyboardPreview"
            />
          </div>
          <span class="sd-drawer__clock">
            <span class="sd-drawer__label">{{ store.t('sd.accepted') }}</span>
            <span data-testid="sd-accepted">
              {{ sd.positionMs === null ? '—' : formatClock(sd.positionMs) }}
            </span>
          </span>
        </div>
        <p class="sd-drawer__hint sd-drawer__track-hint" data-testid="sd-track-hint">
          {{ store.t('sd.trackHint') }}
        </p>
        <p v-if="trackNote" class="sd-drawer__hint" data-testid="sd-track-note">
          {{ trackNoteLabel }}
        </p>
      </template>

      <div class="sd-drawer__speeds" role="group" :aria-label="store.t('sd.speed')">
        <span class="sd-drawer__label">{{ store.t('sd.speed') }}</span>
        <button type="button" class="seg seg--active" :aria-pressed="true" data-testid="sd-speed-1">
          1x
        </button>
        <button
          v-for="speed in [4, 16]"
          :key="speed"
          type="button"
          class="seg"
          disabled
          :aria-pressed="false"
          :title="store.t('sd.speedDeferred')"
          :aria-label="`${speed}x · ${store.t('sd.speedDeferred')}`"
          :data-testid="`sd-speed-${speed}`"
        >
          {{ speed }}x
        </button>
        <span class="sd-drawer__label" data-testid="sd-speed-deferred">
          {{ store.t('sd.speedDeferred') }}
        </span>
      </div>

      <p v-if="sd.error" class="sd-drawer__error sd-drawer__inline" data-testid="sd-message">
        <Icon name="warning" :size="14" /> {{ store.t(errorKey) }}
      </p>
    </template>

    <footer class="sd-drawer__foot">
      <p v-if="sd.seeking" class="sd-drawer__hint" data-testid="sd-seeking">
        <span class="spinner" aria-hidden="true" /> {{ store.t('sd.seeking') }}
      </p>
      <p v-else-if="sd.closing" class="sd-drawer__hint" data-testid="sd-closing">
        <span class="spinner" aria-hidden="true" /> {{ store.t('sd.closing') }}
      </p>
      <button
        type="button"
        class="btn btn--outline btn--small"
        data-testid="sd-seek"
        :disabled="sd.seeking || sd.closing || previewMs === null || daySegments.length === 0"
        @click="previewMs === null ? undefined : seekTo(previewMs)"
      >
        {{ store.t('sd.seek') }}
      </button>
      <button
        v-if="sd.liveReturned"
        type="button"
        class="btn btn--small sd-drawer__live"
        data-testid="sd-retry-swap"
        :disabled="sd.closing"
        @click="store.retrySdSwap()"
      >
        <Icon name="retry" :size="13" /> {{ store.t('sd.retrySwap') }}
      </button>
      <button
        v-if="playing && !sd.liveReturned"
        type="button"
        class="btn btn--small sd-drawer__live"
        data-testid="sd-live"
        :disabled="sd.closing"
        @click="store.closeSd()"
      >
        <Icon name="play" :size="13" /> {{ store.t('sd.live') }}
      </button>
    </footer>
  </div>
</template>
