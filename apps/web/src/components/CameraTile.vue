<script setup lang="ts">
/**
 * One grid tile.
 *
 * C07 has no player: the states here are the UI state machine C08 attaches to. `ready`
 * means "player interface ready", never a live-video claim. Capability controls are only
 * rendered when the device advertises the capability (DEV-03/VID-11/13/16); the actions
 * themselves are deferred to C08 and say so.
 */
import { computed } from "vue";

import Icon from "./Icon.vue";
import { useAppStore } from "../stores/context";
import type { Device } from "../ipc/types";
import type { TileState } from "../stores/app";
import type { MessageKey } from "../i18n/locales";

const props = defineProps<{ device: Device | null; tile: TileState; index: number }>();
const store = useAppStore();

const PHASE_KEYS: Record<TileState["phase"], MessageKey> = {
  idle: "grid.emptySlot",
  connecting: "grid.tile.connecting",
  ready: "grid.tile.ready",
  reconnecting: "status.reconnecting",
  error: "grid.tile.error",
  stopped: "grid.tile.stopped",
  unsupported: "grid.tile.unsupported",
};

const phaseLabel = computed(() => {
  if (props.tile.phase === "reconnecting") {
    return store.t("grid.tile.reconnecting", { attempt: Math.max(1, props.tile.attempt) });
  }
  return store.t(PHASE_KEYS[props.tile.phase]);
});

const busy = computed(
  () => props.tile.phase === "connecting" || props.tile.phase === "reconnecting",
);

const failureText = computed(() =>
  props.tile.failure === "device_offline"
    ? store.t("grid.tile.offlineReason")
    : store.t("grid.tile.errorReason"),
);

const ariaLabel = computed(() => {
  if (!props.device) return store.t("a11y.tileEmpty", { index: props.index + 1 });
  return store.t("a11y.tile", { index: props.index + 1, name: props.device.name });
});

interface TileAction {
  key: string;
  icon: "ptz" | "lens" | "sd" | "snapshot" | "recording";
  labelKey: MessageKey;
  featureKey: MessageKey;
}

const capabilityActions = computed<TileAction[]>(() => {
  const device = props.device;
  if (!device) return [];
  const actions: TileAction[] = [];
  if (device.capabilities.ptz)
    actions.push({ key: "ptz", icon: "ptz", labelKey: "grid.tile.ptz", featureKey: "feature.ptz" });
  if (device.capabilities.dualLens)
    actions.push({
      key: "dual",
      icon: "lens",
      labelKey: "grid.tile.dualLens",
      featureKey: "feature.dualLens",
    });
  if (device.capabilities.sdPlayback)
    actions.push({
      key: "sd",
      icon: "sd",
      labelKey: "grid.tile.sdPlayback",
      featureKey: "feature.sdPlayback",
    });
  if (device.capabilities.snapshot)
    actions.push({
      key: "snapshot",
      icon: "snapshot",
      labelKey: "grid.tile.snapshot",
      featureKey: "feature.snapshot",
    });
  if (device.capabilities.recording)
    actions.push({
      key: "recording",
      icon: "recording",
      labelKey: "grid.tile.recording",
      featureKey: "feature.recording",
    });
  return actions;
});

function remove(): void {
  void store.removeDevice(props.index);
}
</script>

<template>
  <article
    class="tile"
    :class="[`tile--${tile.phase}`, { 'tile--empty': !device, 'tile--busy': busy }]"
    :data-testid="`tile-${index}`"
    tabindex="0"
    role="group"
    :aria-label="ariaLabel"
    :aria-busy="busy ? 'true' : 'false'"
  >
    <div class="tile__media" aria-hidden="true">
      <span class="tile__scanline" />
      <span class="tile__vignette" />
    </div>

    <header class="tile__head">
      <span class="tile__index" aria-hidden="true">{{ index + 1 }}</span>
      <span class="tile__name">{{ device?.name ?? store.t('grid.emptySlot') }}</span>
      <span v-if="device?.shared" class="badge badge--shared">{{ store.t('deviceList.shared') }}</span>
      <span v-if="device" class="state-chip" :class="`state-chip--${tile.phase}`" :data-testid="`tile-phase-${index}`">
        {{ phaseLabel }}
      </span>
    </header>

    <div class="tile__body">
      <template v-if="!device">
        <Icon name="plus" :size="22" />
        <span class="tile__empty-title">{{ store.t('grid.emptySlot') }}</span>
        <span class="tile__hint">{{ store.t('grid.emptySlotHint') }}</span>
      </template>

      <template v-else-if="busy">
        <span class="spinner" aria-hidden="true" />
        <span class="tile__hint">{{ phaseLabel }}</span>
      </template>

      <template v-else-if="tile.phase === 'ready'">
        <span class="tile__lens" aria-hidden="true"><Icon name="camera" :size="26" /></span>
        <span class="tile__ready-title">{{ store.t('grid.tile.placeholderTitle') }}</span>
        <span class="tile__hint">{{ store.t('grid.tile.readyHint') }}</span>
      </template>

      <template v-else-if="tile.phase === 'unsupported'">
        <Icon name="warning" :size="22" />
        <span class="tile__ready-title">{{ store.t('grid.tile.unsupported') }}</span>
        <span class="tile__hint">{{ store.t('grid.tile.unsupportedHint') }}</span>
      </template>

      <template v-else-if="tile.phase === 'error'">
        <Icon name="warning" :size="22" />
        <span class="tile__ready-title">{{ failureText }}</span>
        <span class="tile__hint">{{ store.t('grid.tile.retryHint') }}</span>
        <button
          type="button"
          class="btn btn--small btn--outline"
          :data-testid="`tile-retry-${index}`"
          @click="store.retryTile(index)"
        >
          <Icon name="retry" :size="13" /> {{ store.t('action.retry') }}
        </button>
      </template>

      <template v-else-if="tile.phase === 'stopped'">
        <Icon name="stop" :size="22" />
        <span class="tile__hint">{{ store.t('grid.tile.stopped') }}</span>
        <button
          type="button"
          class="btn btn--small btn--outline"
          :data-testid="`tile-resume-${index}`"
          @click="store.resumeTile(index)"
        >
          <Icon name="play" :size="13" /> {{ store.t('action.start') }}
        </button>
      </template>
    </div>

    <footer v-if="device" class="tile__foot">
      <div class="tile__caps">
        <button
          v-for="action in capabilityActions"
          :key="action.key"
          type="button"
          class="cap-btn"
          :data-testid="`tile-${action.key}-${index}`"
          :title="store.t(action.labelKey)"
          :aria-label="store.t(action.labelKey)"
          @click="store.deferredFeature(action.featureKey)"
        >
          <Icon :name="action.icon" :size="14" />
        </button>
      </div>
      <div class="tile__actions">
        <button
          type="button"
          class="cap-btn"
          :class="{ 'cap-btn--on': !tile.muted }"
          :data-testid="`tile-mute-${index}`"
          :aria-pressed="!tile.muted"
          :aria-label="tile.muted ? store.t('grid.tile.unmute') : store.t('grid.tile.mute')"
          :title="tile.muted ? store.t('grid.tile.unmute') : store.t('grid.tile.mute')"
          @click="store.toggleMute(index)"
        >
          <Icon :name="tile.muted ? 'mute' : 'unmute'" :size="14" />
        </button>
        <button
          v-if="tile.phase === 'stopped'"
          type="button"
          class="cap-btn"
          :data-testid="`tile-play-${index}`"
          :aria-label="store.t('action.start')"
          :title="store.t('action.start')"
          @click="store.resumeTile(index)"
        >
          <Icon name="play" :size="14" />
        </button>
        <button
          v-else
          type="button"
          class="cap-btn"
          :data-testid="`tile-stop-${index}`"
          :aria-label="store.t('action.stop')"
          :title="store.t('action.stop')"
          @click="store.stopTile(index)"
        >
          <Icon name="stop" :size="14" />
        </button>
        <button
          type="button"
          class="cap-btn"
          :data-testid="`tile-fullscreen-${index}`"
          :aria-pressed="store.state.tileFullscreenSlot === index"
          :aria-label="store.t('grid.tile.fullscreen')"
          :title="store.t('grid.tile.fullscreen')"
          @click="store.setTileFullscreen(store.state.tileFullscreenSlot === index ? null : index)"
        >
          <Icon name="expand" :size="14" />
        </button>
        <button
          type="button"
          class="cap-btn cap-btn--danger"
          :data-testid="`tile-remove-${index}`"
          :aria-label="store.t('action.removeFromGrid')"
          :title="store.t('action.removeFromGrid')"
          @click="remove"
        >
          <Icon name="close" :size="14" />
        </button>
      </div>
    </footer>
  </article>
</template>
