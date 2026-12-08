<script setup lang="ts">
/**
 * Camera grid for 1/4/9/16 slots, plus the single-tile fullscreen focus.
 *
 * Fullscreen is a **CSS focus of the same mounted tile**: the grid (and every CameraTile /
 * `<video>` / player session) stays mounted, only the focused tile is lifted over the grid.
 * This is deliberate (C08b-R05): an overlay that re-mounts the tile would tear down the live
 * MSE session on entry and again on exit. A UI transition must never replace the element.
 */
import { computed } from "vue";

import Icon from "./Icon.vue";
import CameraTile from "./CameraTile.vue";
import { useAppStore } from "../stores/context";

const store = useAppStore();
const gridClass = computed(() => `grid--${store.state.layout.grid}`);
const focusedSlot = computed(() => store.state.tileFullscreenSlot);
const focusedTile = computed(() =>
  focusedSlot.value === null ? null : store.state.tiles[focusedSlot.value] ?? null,
);
</script>

<template>
  <section class="grid-wrap" :aria-label="store.t('a11y.grid')">
    <p
      v-if="store.state.layout.grid === 'sixteen'"
      class="grid-notice"
      role="note"
      data-testid="grid16-deferred-notice"
    >
      <Icon name="warning" :size="14" />
      <span>{{ store.t('grid.forkNotice') }}</span>
    </p>
    <div
      class="grid"
      :class="[gridClass, focusedSlot !== null && focusedTile ? 'grid--focused' : '']"
      data-testid="camera-grid"
    >
      <CameraTile
        v-for="(tile, index) in store.state.tiles"
        :key="tile.slot"
        :class="{ 'tile--focused': focusedSlot === index }"
        :device="store.slots.value[index] ?? null"
        :tile="tile"
        :index="index"
      />
    </div>
    <div
      v-if="focusedSlot !== null && focusedTile"
      class="grid__focus-overlay"
      data-testid="tile-fullscreen-overlay"
    >
      <button
        type="button"
        class="btn btn--small btn--outline grid__exit"
        data-testid="tile-fullscreen-exit"
        @click="store.setTileFullscreen(null)"
      >
        <Icon name="shrink" :size="13" />
        {{ store.t('grid.tile.exitFullscreen') }}
      </button>
    </div>
  </section>
</template>
