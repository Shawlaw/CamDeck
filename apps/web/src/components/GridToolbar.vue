<script setup lang="ts">
/** Grid toolbar: 1/4/9/16 picker (16 marked fork-only), auto layout, zoom, fullscreen. */
import { computed } from "vue";

import Icon from "./Icon.vue";
import { useAppStore } from "../stores/context";
import { GRID_LABEL, type GridSize } from "../ipc/types";
import { gridOrder } from "../stores/app";

const store = useAppStore();
const autoLayout = computed(() => store.state.settings.autoLayout);
const grid = computed(() => store.state.layout.grid);
const sizes = computed(() => gridOrder());

function pick(size: GridSize): void {
  void store.setGrid(size);
}
</script>

<template>
  <div class="toolbar">
    <div class="toolbar__group" role="group" :aria-label="store.t('a11y.layoutGroup')">
      <span class="toolbar__label"><Icon name="grid" :size="14" />{{ store.t('grid.title') }}</span>
      <button
        v-for="size in sizes"
        :key="size"
        type="button"
        class="seg"
        :class="{ 'seg--active': grid === size, 'seg--fork': size === 'sixteen' }"
        :data-testid="`grid-size-${size}`"
        :aria-pressed="grid === size"
        :title="size === 'sixteen' ? store.t('grid.forkHint') : undefined"
        @click="pick(size)"
      >
        {{ GRID_LABEL[size] }}
        <span v-if="size === 'sixteen'" class="seg__badge">{{ store.t('grid.forkBadge') }}</span>
      </button>
    </div>

    <button
      type="button"
      class="toggle"
      :class="{ 'toggle--on': autoLayout }"
      :aria-pressed="autoLayout"
      data-testid="auto-layout-toggle"
      :title="store.t('grid.autoHint')"
      @click="store.setAutoLayout(!autoLayout)"
    >
      <span class="toggle__track" aria-hidden="true"><span class="toggle__thumb" /></span>
      {{ store.t('grid.auto') }}
    </button>

    <span class="toolbar__occupancy" data-testid="grid-occupancy">
      {{ store.t('grid.occupancy', { used: store.occupiedCount.value, total: store.gridCapacity.value }) }}
    </span>

    <span class="toolbar__spacer" />

    <div class="zoom" role="group" :aria-label="store.t('a11y.zoom')">
      <button
        type="button"
        class="btn btn--icon"
        data-testid="zoom-out"
        :aria-label="store.t('action.zoomOut')"
        :title="store.t('action.zoomOut')"
        @click="store.zoomBy(-10)"
      >
        <Icon name="minus" :size="14" />
      </button>
      <button
        type="button"
        class="zoom__value"
        data-testid="zoom-value"
        :title="store.t('action.zoomReset')"
        @click="store.resetZoom()"
      >
        {{ store.state.settings.zoomPercent }}%
      </button>
      <button
        type="button"
        class="btn btn--icon"
        data-testid="zoom-in"
        :aria-label="store.t('action.zoomIn')"
        :title="store.t('action.zoomIn')"
        @click="store.zoomBy(10)"
      >
        <Icon name="plus" :size="14" />
      </button>
    </div>

    <button
      type="button"
      class="btn btn--icon"
      data-testid="app-fullscreen"
      :aria-pressed="store.state.appFullscreen"
      :aria-label="store.state.appFullscreen ? store.t('action.exitFullscreen') : store.t('action.fullscreen')"
      :title="store.t('action.fullscreen')"
      @click="store.toggleAppFullscreen()"
    >
      <Icon :name="store.state.appFullscreen ? 'shrink' : 'expand'" :size="15" />
    </button>
  </div>
</template>
