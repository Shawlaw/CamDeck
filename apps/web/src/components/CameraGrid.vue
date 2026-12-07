<script setup lang="ts">
/** Camera grid for 1/4/9/16 slots, plus the single-tile fullscreen overlay. */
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
const focusedDevice = computed(() =>
  focusedSlot.value === null ? null : store.slots.value[focusedSlot.value] ?? null,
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
    <div v-if="focusedSlot !== null && focusedTile" class="grid grid--focus" data-testid="tile-fullscreen-overlay">
      <CameraTile :device="focusedDevice" :tile="focusedTile" :index="focusedSlot" />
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
    <div v-else class="grid" :class="gridClass" data-testid="camera-grid">
      <CameraTile
        v-for="(tile, index) in store.state.tiles"
        :key="`${index}-${tile.deviceId ?? 'empty'}`"
        :device="store.slots.value[index] ?? null"
        :tile="tile"
        :index="index"
      />
    </div>
  </section>
</template>
