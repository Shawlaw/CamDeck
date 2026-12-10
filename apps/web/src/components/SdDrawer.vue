<script setup lang="ts">
/**
 * C09b SD timeline drawer.
 *
 * The drawer renders the recorded runs the core fetched from the engine's capability-gated
 * `/api/xiaomi/timeline` route and asks the core to seek (`sd_seek`) or return to live
 * (`sd_live`). It never talks to the engine itself and never receives a capability token;
 * the renderer only ever has the closed wire shapes in `ipc/types.ts`.
 *
 * Honest limits (kept in the copy, not only in code):
 * * The position shown as confirmed is the engine-acknowledged `fileStartMs + offsetMs`,
 *   never the requested slider value.
 * * 1x is the delivered speed; 4x/16x are shown as deferred until a real camera proves the
 *   MISS-side semantics, and no acknowledgement is presented as proof they took effect.
 * * Closing returns the stream to live first. If that fails the drawer stays open with a
 *   retryable error instead of pretending the camera is live again.
 */
import { computed, onMounted, ref, watch } from "vue";

import Icon from "./Icon.vue";
import { useAppStore } from "../stores/context";

const store = useAppStore();
const sd = computed(() => store.state.sd);
/** Whether the grid is in single-tile focus (the drawer then docks to the right edge). */
const focusMode = computed(() => store.state.tileFullscreenSlot !== null);
const root = ref<HTMLElement | null>(null);
/** Slider/segment selection (the *requested* position, not the confirmed one). */
const requestedMs = ref<number | null>(null);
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

// A new timeline/day must not leave the slider outside its own range.
watch(
  [firstMs, lastMs],
  ([first, last]) => {
    if (first === 0 && last === 0) {
      requestedMs.value = null;
      return;
    }
    if (requestedMs.value === null || requestedMs.value < first || requestedMs.value > last) {
      requestedMs.value = first;
    }
  },
  { immediate: true },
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

/** Convert a selection to whole Unix seconds (the engine rejects sub-second seeks). */
function wholeSeconds(ms: number): number {
  return Math.floor(ms / 1000) * 1000;
}

async function seekTo(timestampMs: number): Promise<void> {
  const target = wholeSeconds(timestampMs);
  requestedMs.value = target;
  await store.sdSeek(target);
}

async function onSlider(): Promise<void> {
  if (requestedMs.value === null) return;
  await seekTo(requestedMs.value);
}

function isConfirmedHere(startMs: number, endMs: number): boolean {
  const position = sd.value.positionMs;
  return position !== null && position >= startMs && position <= endMs;
}

const errorKey = computed(() => sd.value.error ?? "sd.error");
const playing = computed(() => sd.value.needsLive || sd.value.seeking || sd.value.closing);

// Opening the drawer moves keyboard focus into it, so its controls are reachable with Tab
// immediately (the panel is a non-modal dialog above the focused tile). The root itself is
// the first stop; native tab order then visits close → day → track → segments → slider →
// speed → seek → back-to-live.
onMounted(() => {
  root.value?.focus({ preventScroll: true });
});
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

      <p v-if="daySegments.length === 0" class="sd-drawer__hint" data-testid="sd-empty">
        {{ store.t('sd.empty') }}
      </p>

      <template v-else>
        <div class="sd-drawer__time">
          <span>{{ formatClock(firstMs) }}</span>
          <span>{{ formatClock(lastMs) }}</span>
        </div>

        <div
          class="sd-drawer__track"
          role="group"
          :aria-label="store.t('sd.title')"
          data-testid="sd-track"
        >
          <button
            v-for="(segment, index) in daySegments"
            :key="`${segment.startMs}-${index}`"
            type="button"
            class="sd-drawer__run"
            :class="{ 'sd-drawer__run--active': isConfirmedHere(segment.startMs, segment.endMs) }"
            :style="{
              left: barOffset(segment.startMs),
              width: barWidth(segment.startMs, segment.endMs),
            }"
            :data-testid="`sd-segment-${index}`"
            :title="formatClock(segment.startMs)"
            :aria-label="formatClock(segment.startMs)"
            @click="seekTo(segment.startMs)"
          />
        </div>

        <div class="sd-drawer__scrub">
          <label class="sd-drawer__label" for="sd-position">{{ store.t('sd.position') }}</label>
          <input
            id="sd-position"
            v-model.number="requestedMs"
            class="sd-drawer__slider"
            type="range"
            :min="firstMs"
            :max="lastMs"
            step="1000"
            data-testid="sd-position"
            :disabled="sd.seeking || sd.closing"
            @change="onSlider"
          />
          <span class="sd-drawer__clock">
            <span class="sd-drawer__label">{{ store.t('sd.accepted') }}</span>
            <span data-testid="sd-accepted">
              {{ sd.positionMs === null ? '—' : formatClock(sd.positionMs) }}
            </span>
          </span>
        </div>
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
        :disabled="sd.seeking || sd.closing || requestedMs === null || daySegments.length === 0"
        @click="requestedMs === null ? undefined : seekTo(requestedMs)"
      >
        {{ store.t('sd.seek') }}
      </button>
      <button
        v-if="playing"
        type="button"
        class="btn btn--small"
        data-testid="sd-live"
        :disabled="sd.closing"
        @click="store.closeSd()"
      >
        <Icon name="play" :size="13" /> {{ store.t('sd.live') }}
      </button>
    </footer>
  </div>
</template>
