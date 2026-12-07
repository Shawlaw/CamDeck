<script setup lang="ts">
/** Bottom status bar: engine, data provenance, loopback origin, layout/zoom, shortcuts. */
import { computed } from "vue";

import Icon from "./Icon.vue";
import { useAppStore } from "../stores/context";
import { GRID_LABEL } from "../ipc/types";

const store = useAppStore();
const engineClass = computed(() => {
  switch (store.state.engine.state) {
    case "ready":
      return "dot--ok";
    case "error":
      return "dot--error";
    case "unavailable":
      return "dot--idle";
    default:
      return "dot--warn";
  }
});
const sourceKey = computed(() =>
  store.state.about?.dataSource === "mock" ? "source.mock" : "source.live",
);
</script>

<template>
  <footer class="statusbar">
    <span class="statusbar__item" data-testid="status-engine">
      <span class="dot" :class="engineClass" aria-hidden="true" />
      <Icon name="engine" :size="13" />
      {{ store.t('engine.title') }} · {{ store.t(store.engineLabelKey.value) }}
      <span v-if="store.state.engine.port" class="statusbar__muted">
        {{ store.t('engine.port', { port: store.state.engine.port }) }}
      </span>
    </span>
    <span class="statusbar__item" data-testid="status-source">
      <Icon :name="store.state.about?.dataSource === 'mock' ? 'eye' : 'shield'" :size="13" />
      {{ store.t(sourceKey) }}
    </span>
    <span v-if="store.state.origin" class="statusbar__item" data-testid="status-origin">
      <Icon name="globe" :size="13" />
      <code>{{ store.state.origin.origin }}</code>
    </span>
    <span class="statusbar__spacer" />
    <span class="statusbar__item" data-testid="status-layout">
      {{ store.t('statusBar.layout', { grid: GRID_LABEL[store.state.layout.grid] }) }}
    </span>
    <span class="statusbar__item" data-testid="status-zoom">
      {{ store.t('statusBar.zoom', { percent: store.state.settings.zoomPercent }) }}
    </span>
    <span class="statusbar__hint">{{ store.t('statusBar.shortcuts') }}</span>
  </footer>
</template>
