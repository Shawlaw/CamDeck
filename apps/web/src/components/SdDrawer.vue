<script setup lang="ts">
/**
 * C09b SD timeline drawer.
 *
 * The drawer renders the recorded runs the core fetched from the engine's capability-gated
 * `/api/xiaomi/timeline` route and asks the core to seek (`sd_seek`) or return to live
 * (`sd_live`). It never talks to the engine itself and never receives a capability token;
 * the renderer only ever has the closed wire shapes in `ipc/types.ts`.
 */
import { computed, ref, watch } from "vue";

import Icon from "./Icon.vue";
import { useAppStore } from "../stores/context";

const store = useAppStore();
const chosenMs = ref<number | null>(null);

const sd = computed(() => store.state.sd);

const firstMs = computed(() => sd.value.segments[0]?.startMs ?? 0);
const lastMs = computed(() => {
  const segments = sd.value.segments;
  const last = segments[segments.length - 1];
  return last ? last.endMs : 0;
});

watch(
  () => store.state.sd.positionMs,
  (position) => {
    chosenMs.value = position;
  },
  { immediate: true },
);

function formatClock(ms: number): string {
  const date = new Date(ms);
  const pad = (value: number): string => String(value).padStart(2, "0");
  return `${date.toLocaleDateString()} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

/** Width of one timeline run relative to the whole window (min 2% so tiny runs stay visible). */
function barWidth(startMs: number, endMs: number): string {
  const span = Math.max(1, lastMs.value - firstMs.value);
  return `${Math.max(2, ((endMs - startMs) / span) * 100)}%`;
}

function barOffset(startMs: number): string {
  const span = Math.max(1, lastMs.value - firstMs.value);
  return `${Math.max(0, ((startMs - firstMs.value) / span) * 100)}%`;
}

async function seekTo(timestampMs: number): Promise<void> {
  chosenMs.value = timestampMs;
  await store.sdSeek(timestampMs);
}

async function onSlider(): Promise<void> {
  if (chosenMs.value === null) return;
  await store.sdSeek(chosenMs.value);
}
</script>

<template>
  <div class="sd-drawer" role="dialog" aria-modal="false" :aria-label="store.t('sd.title')" data-testid="sd-drawer">
    <header class="sd-drawer__head">
      <div>
        <h3><Icon name="sd" :size="15" /> {{ store.t('sd.title') }}</h3>
        <p class="sd-drawer__stream">{{ sd.streamId }}</p>
      </div>
      <button
        type="button"
        class="btn btn--icon btn--ghost"
        data-testid="sd-close"
        :aria-label="store.t('sd.close')"
        :title="store.t('sd.close')"
        @click="store.closeSd()"
      >
        <Icon name="close" :size="14" />
      </button>
    </header>

    <p v-if="sd.phase === 'loading'" class="sd-drawer__hint" data-testid="sd-loading">
      <span class="spinner" aria-hidden="true" /> {{ store.t('sd.loading') }}
    </p>

    <p v-else-if="sd.phase === 'error'" class="sd-drawer__error" data-testid="sd-error">
      <Icon name="warning" :size="14" /> {{ store.t('sd.error') }}
      <span v-if="sd.errorCode" class="sd-drawer__code">· {{ sd.errorCode }}</span>
    </p>

    <template v-else-if="sd.phase === 'ready'">
      <p v-if="sd.segments.length === 0" class="sd-drawer__hint" data-testid="sd-empty">
        {{ store.t('sd.empty') }}
      </p>

      <div v-else class="sd-drawer__time">
        <span>{{ formatClock(firstMs) }}</span>
        <span>{{ formatClock(lastMs) }}</span>
      </div>

      <div
        v-if="sd.segments.length"
        class="sd-drawer__track"
        role="group"
        :aria-label="store.t('sd.title')"
        data-testid="sd-track"
      >
        <button
          v-for="(segment, index) in sd.segments"
          :key="`${segment.startMs}-${index}`"
          type="button"
          class="sd-drawer__run"
          :class="{ 'sd-drawer__run--active': chosenMs === segment.startMs }"
          :style="{ left: barOffset(segment.startMs), width: barWidth(segment.startMs, segment.endMs) }"
          :data-testid="`sd-segment-${index}`"
          :title="formatClock(segment.startMs)"
          :aria-label="formatClock(segment.startMs)"
          @click="seekTo(segment.startMs)"
        />
      </div>

      <div v-if="sd.segments.length" class="sd-drawer__scrub">
        <label class="sd-drawer__label" for="sd-position">{{ store.t('sd.position') }}</label>
        <input
          id="sd-position"
          v-model.number="chosenMs"
          class="sd-drawer__slider"
          type="range"
          :min="firstMs"
          :max="lastMs"
          step="1000"
          data-testid="sd-position"
          @change="onSlider"
        />
        <span class="sd-drawer__clock" data-testid="sd-position-label">
          {{ chosenMs === null ? '—' : formatClock(chosenMs) }}
        </span>
      </div>

      <div class="sd-drawer__speeds" role="group" :aria-label="store.t('sd.speed')">
        <span class="sd-drawer__label">{{ store.t('sd.speed') }}</span>
        <button
          v-for="speed in [1, 4, 16]"
          :key="speed"
          type="button"
          class="seg"
          :class="{ 'seg--active': sd.speed === speed }"
          :aria-pressed="sd.speed === speed"
          :data-testid="`sd-speed-${speed}`"
          @click="store.setSdSpeed(speed)"
        >
          {{ speed }}x
        </button>
      </div>
    </template>

    <footer class="sd-drawer__foot">
      <button type="button" class="btn btn--outline btn--small" data-testid="sd-live" @click="store.sdLive()">
        <Icon name="play" :size="13" /> {{ store.t('sd.live') }}
      </button>
      <button
        v-if="sd.segments.length"
        type="button"
        class="btn btn--small"
        data-testid="sd-seek"
        @click="chosenMs === null ? undefined : seekTo(chosenMs)"
      >
        {{ store.t('sd.seek') }}
      </button>
    </footer>
  </div>
</template>
