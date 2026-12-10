<script setup lang="ts">
/**
 * One grid tile.
 *
 * C07 has no player: the states here are the UI state machine C08 attaches to. `ready`
 * means "player interface ready", never a live-video claim. Capability controls are only
 * rendered when the device advertises the capability (DEV-03/VID-11/13/16); the actions
 * themselves are deferred to C08 and say so.
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";

import CameraControlsPanel from "./CameraControlsPanel.vue";
import Icon from "./Icon.vue";
import { useAppStore } from "../stores/context";
import type { Device } from "../ipc/types";
import type { TileState } from "../stores/app";
import type { MessageKey } from "../i18n/locales";
import { TileController } from "../player/controller";

const props = defineProps<{ device: Device | null; tile: TileState; index: number }>();
const store = useAppStore();

// ---------------------------------------------------------------- C08 live player
const videoEl = ref<HTMLVideoElement | null>(null);
const audioEl = ref<HTMLAudioElement | null>(null);
let controller: TileController | null = null;

const engineOrigin = computed(() => {
  const port = store.state.engine.port;
  return typeof port === "number" && port > 0 ? `http://127.0.0.1:${port}` : null;
});

/** Diagnostics-only blocker trace for the C08 E2E driver (no secrets). */
const blockers = (globalThis as unknown as { __CAMDECK_E2E_BLOCKERS__?: { calls: number; reasons: string[]; enabledTransitions?: number } })
  .__CAMDECK_E2E_BLOCKERS__ ?? { calls: 0, reasons: [] };
(
  globalThis as unknown as { __CAMDECK_E2E_BLOCKERS__?: { calls: number; reasons: string[]; enabledTransitions?: number } }
).__CAMDECK_E2E_BLOCKERS__ = blockers;

let controllerVideo: HTMLVideoElement | null = null;

function teardownPlayer(): void {
  if (!controller) return;
  store.detachController(props.index, controller);
  void controller.close();
  controller = null;
  controllerVideo = null;
}

function teardown(): void {
  teardownPlayer();
  // C09B-R04: a tile can record without a (live) player session, so release the core's
  // tile-addressed session/recording on unmount, not only when a controller exists. This
  // is deliberately separate from `teardownPlayer`, which also runs on playback retries.
  void store.releaseTile(props.index);
}

/**
 * Creates the tile player only when the real engine origin exists. The controller is
 * component-owned (open on mount/ready, close on unmount/layout change/stop), which is the
 * ADR-0004 §5.1 per-tile lifecycle.
 */
function ensurePlayer(): void {
  blockers.calls += 1;
  const block = (reason: string): void => {
    if (props.index === 0 && blockers.reasons.length < 40) blockers.reasons.push(reason);
  };
  if (!store.state.playbackEnabled) return block("playback_disabled");
  const device = props.device;
  if (!device) {
    teardownPlayer();
    return block("no_device");
  }
  if (
    controller &&
    (controller.isClosed() ||
      controller.isTerminated() ||
      props.tile.phase === "error" ||
      controller.diagnostics().streamId !== (props.tile.activeStreamId ?? device.id))
  ) {
    // The core may have closed every tile (engine restart / session revoke), or the tile
    // reached a terminal error (its session is already closed): drop the dead controller so
    // this tile can open a fresh session with a new capability on retry/recovery.
    teardownPlayer();
  }
  if (controller && videoEl.value) {
    // Same session, new DOM element: re-attach instead of tearing down (C08-R10). C20: a
    // controller that promoted its own replacement `<video>` (after an SD seek) already
    // displays a connected element; only a **detached** controller element needs a rebind.
    const live = controller.videoElement();
    if (live !== videoEl.value && !live.isConnected) {
      controller.rebindVideo(videoEl.value);
      controllerVideo = videoEl.value;
    }
  }
  if (props.tile.phase !== "ready") return block(`phase_${props.tile.phase}_controller_${Boolean(controller)}`);
  const activeStream = props.tile.activeStreamId ?? device.id;
  const existing = store.getController(props.index);
  if (
    existing &&
    !existing.isClosed() &&
    !existing.isTerminated() &&
    existing.diagnostics().streamId === activeStream
  ) {
    // Single owner: the store's live controller for this tile is reused. If its element was
    // replaced, re-attach the session to the current element instead of creating a new one.
    // C20: never steal the session back from a connected replacement element the controller
    // promoted itself (that would open another engine consumer and restart the reader).
    if (videoEl.value && existing.videoElement() !== videoEl.value && !existing.videoElement().isConnected) {
      existing.rebindVideo(videoEl.value);
    }
    controller = existing;
    controllerVideo = existing.videoElement();
    return;
  }
  if (existing && (existing.isClosed() || existing.isTerminated())) {
    store.detachController(props.index, existing);
  }
  if (controller) return block(`phase_${props.tile.phase}_controller_${Boolean(controller)}`);
  const origin = engineOrigin.value;
  if (!origin) return block("no_engine_origin");
  if (!videoEl.value || !audioEl.value) return block(`no_media_elements_v${Boolean(videoEl.value)}_a${Boolean(audioEl.value)}`);
  let created: TileController;
  try {
    created = new TileController({
    ipc: store.ipc,
    streamId: props.tile.activeStreamId ?? device.id,
    tileIndex: props.index,
    engineOrigin: () => engineOrigin.value,
    muted: props.tile.muted,
    video: videoEl.value,
    audio: audioEl.value,
    onUpdate: (patch) => store.setTilePlayback(props.index, patch),
    // C16g: record *why* the tile stopped, but never override the phase the controller already
    // published. A codec this machine cannot decode is not a generic error: the controller
    // reports `unsupported` (with the H.265 remedy) via `onUpdate` first, and writing
    // `phase: "error"` here clobbered that honest state back to "video unavailable" — the exact
    // symptom that hid the owner's H.265 failure.
    onTerminal: (code) => store.setTilePlayback(props.index, { errorCode: code }),
    });
  } catch (error) {
    return block(`create_fail:${String(error)}`);
  }
  try {
    controller = created;
    controllerVideo = videoEl.value;
    store.attachController(props.index, created);
    void created.open().catch(() => undefined);
  } catch (error) {
    return block(`start_fail:${String(error)}`);
  }
}

watch(
  () => store.state.playbackEnabled,
  (enabled) => {
    blockers.enabledTransitions = (blockers.enabledTransitions ?? 0) + 1;
    if (enabled) ensurePlayer();
  },
);
// Explicit store-driven recovery pass (bootstrap / post-reload / engine-origin change).
// This is the deterministic open path: it does not depend on any other reactive change.
watch(() => store.state.playbackEpoch, ensurePlayer);
watch(() => props.tile.phase, ensurePlayer);
watch(() => props.tile.activeStreamId, ensurePlayer);
// The DOM element can be replaced by a layout re-render; a controller bound to a detached
// <video> would never show frames, so rebind it to the live element.
watch(videoEl, () => {
  // Only re-attach when the bound node really left the document; a live node must not be
  // paused/cleared by a spurious rebind.
  if (controllerVideo && !controllerVideo.isConnected) ensurePlayer();
});
watch(() => props.device?.id, ensurePlayer);
watch(engineOrigin, ensurePlayer);
watch(
  () => props.tile.muted,
  (muted) => {
    void controller?.setMuted(muted);
  },
);
onMounted(ensurePlayer);
onBeforeUnmount(teardown);

function runCapability(action: TileAction): void {
  // Snapshot/recording/SD are core commands that do not depend on a renderer playback
  // session (the core owns the engine consumer), so they stay available even when the
  // synthetic preview cannot play video.
  if (action.key === "snapshot") {
    void store.takeSnapshot(props.index);
    return;
  }
  if (action.key === "recording") {
    void store.toggleRecording(props.index);
    return;
  }
  if (action.key === "sd") {
    void store.openSd(props.index);
    return;
  }
  if (action.key === "controls") {
    // Camera controls (#36) do not depend on a playing tile: the core owns the physical
    // operation, so the panel can open for a power-only or idle camera too.
    store.openCameraControls(props.index);
    return;
  }
  if (!store.state.playbackEnabled) {
    store.deferredFeature(action.featureKey);
    return;
  }
  if (action.key === "dual") {
    // Toggle the selected sensor: request the *other* lens so the second stream opens.
    void store.dualLensSwitch(props.index, props.tile.lens === 0 ? 1 : 0);
  } else {
    store.deferredFeature(action.featureKey);
  }
}

const PHASE_KEYS: Record<TileState["phase"], MessageKey> = {
  idle: "grid.emptySlot",
  connecting: "grid.tile.connecting",
  ready: "grid.tile.ready",
  reconnecting: "status.reconnecting",
  stalled: "grid.tile.stalled",
  error: "grid.tile.error",
  stopped: "grid.tile.stopped",
  unsupported: "grid.tile.unsupported",
};

const phaseLabel = computed(() => {
  if (props.tile.phase === "reconnecting") {
    return store.t("grid.tile.reconnecting", { attempt: Math.max(1, props.tile.attempt) });
  }
  if (props.tile.phase === "stalled") {
    // C17: the header chip is what tells a frozen picture from connecting/failed while the
    // frozen frame stays visible (C18's layout keeps the stage up: `playing` stays true).
    return store.t("grid.tile.stalledWithSeconds", {
      seconds: Math.max(1, props.tile.stallSeconds),
    });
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

/**
 * C17: the stalled label names the elapsed seconds so the owner can tell a slow stream from
 * a frozen one. The frozen frame itself stays visible (C18's layout), so the diagnosis is
 * the header chip + its title + the always-visible toolbar reconnect.
 */
const stallText = computed(() =>
  store.t("grid.tile.stalledHint", { seconds: Math.max(1, props.tile.stallSeconds) }),
);

/**
 * C16g: the honest terminal message for a codec this machine cannot decode.
 *
 * A generic "no video data, retry" is exactly what made the H.265 failure invisible: it told
 * the owner to retry a stream that could never play. This names the codec and the remedy.
 */
const unsupportedText = computed(() => {
  // C22-R08: nothing announced and nothing was measured — the engine answered without a usable
  // `Content-Type`, so the decode path was never even chosen. Naming H.264 (or any codec) here
  // would invent a cause; the honest hint is "no codec information" plus the diagnostics route.
  if (
    props.tile.errorCode === "codec_unsupported" &&
    (!props.tile.codec || props.tile.codec === "unknown")
  ) {
    return store.t("grid.tile.unsupportedNoCodecHint");
  }
  // H.265 has a concrete, actionable remedy (install the OS HEVC extension), so it gets the
  // specific message; any other undecodable codec names itself.
  if (props.tile.codec === "h265") return store.t("grid.tile.unsupportedHint");
  if (props.tile.codec && props.tile.codec !== "unknown") {
    return store.t("grid.tile.unsupportedCodecHint", { codec: codecLabel(props.tile.codec) });
  }
  return store.t("grid.tile.unsupportedHint");
});

/** `h265` → `H.265`, `h264` → `H.264`: the name the owner recognises. */
function codecLabel(codec: string): string {
  const match = /^h(26[45])$/i.exec(codec);
  return match ? `H.${match[1]}` : codec.toUpperCase();
}

/** Whether retrying this tile can plausibly change anything (C16g: codec errors cannot). */
const retryable = computed(
  () => props.tile.errorCode !== "codec_unsupported_h265" && props.tile.errorCode !== "codec_unsupported",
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
  // Camera controls (#36): a **single** trigger covers both the PTZ pad and physical power.
  // It reuses the old PTZ slot so the nine-up toolbar still fits ten compact controls at the
  // 960x640 minimum (C19); a power-only camera uses the same trigger. Shared/read-only slots
  // have no opaque control target and therefore no controls at all.
  if (device.controlId) {
    actions.push({
      key: "controls",
      icon: "ptz",
      labelKey: "grid.tile.cameraControls",
      featureKey: "feature.cameraControls",
    });
  }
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
    :class="[`tile--${tile.phase}`, { 'tile--empty': !device, 'tile--busy': busy, 'tile--playing': tile.playing, 'tile--recording': tile.recording }]"
    :data-testid="`tile-${index}`"
    tabindex="0"
    role="group"
    :aria-label="ariaLabel"
    :aria-busy="busy ? 'true' : 'false'"
  >
    <audio ref="audioEl" />
    <div class="tile__media" aria-hidden="true">
      <span class="tile__scanline" />
      <span class="tile__vignette" />
    </div>

    <header class="tile__head">
      <span class="tile__index" aria-hidden="true">{{ index + 1 }}</span>
      <span class="tile__name">{{ device?.name ?? store.t('grid.emptySlot') }}</span>
      <span v-if="device?.shared" class="badge badge--shared">{{ store.t('deviceList.shared') }}</span>
      <span
        v-if="tile.transport"
        class="chip"
        :data-testid="`tile-transport-${index}`"
        :title="store.t('grid.tile.transport')"
      >{{ tile.transport.toUpperCase() }}</span>
      <span v-if="device" class="state-chip" :class="`state-chip--${tile.phase}`" :data-testid="`tile-phase-${index}`" :title="tile.phase === 'stalled' ? stallText : undefined">
        {{ phaseLabel }}
      </span>
      <span
        v-if="tile.recording"
        class="chip chip--rec"
        :data-testid="`tile-recording-badge-${index}`"
        :title="`${store.t('grid.tile.recordingA11y')} · ${(tile.recordingBytes / 1024).toFixed(0)} KiB`"
      >
        <span class="rec-dot" aria-hidden="true" />{{ store.t('grid.tile.recordingBadge') }}
      </span>
    </header>

    <!--
      C19: the live picture owns a dedicated stage instead of the whole tile, in **every**
      grid. The stage is a normal-flow flex row between the header and the toolbar, so the
      chrome reserves its own height and the picture (including the camera's burned-in OSD)
      is never painted under it; the multi-camera grids get a compact chrome tier so the
      reserved space stays proportionate in a small tile. The `<video>` element itself is
      unchanged (same ref, same player binding).
    -->
    <div class="tile__stage" :data-testid="`tile-stage-${index}`">
      <video
        ref="videoEl"
        class="tile__video"
        :class="{ 'tile__video--on': tile.playing }"
        :data-testid="`tile-video-${index}`"
        autoplay
        muted
        playsinline
      />
    </div>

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
        <span class="tile__hint" :data-testid="`tile-unsupported-hint-${index}`">{{ unsupportedText }}</span>
        <button
          type="button"
          class="btn btn--small btn--outline"
          :data-testid="`tile-unsupported-retry-${index}`"
          @click="store.retryTile(index)"
        >
          <Icon name="retry" :size="13" /> {{ store.t('action.retry') }}
        </button>
      </template>

      <template v-else-if="tile.phase === 'error'">
        <Icon name="warning" :size="22" />
        <span class="tile__ready-title">{{ failureText }}</span>
        <span class="tile__hint">{{ store.t('grid.tile.retryHint') }}</span>
        <button
          v-if="retryable"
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
          @click="runCapability(action)"
        >
          <Icon :name="action.icon" :size="14" />
        </button>
      </div>
      <div class="tile__actions">
        <!-- C17: reconnect is always reachable, even when the tile looks healthy: a frozen
             picture with no affordance was the defect this task exists to remove. -->
        <button
          type="button"
          class="cap-btn"
          :data-testid="`tile-reconnect-${index}`"
          :aria-label="store.t('action.reconnect')"
          :title="store.t('action.reconnect')"
          @click="store.retryTile(index)"
        >
          <Icon name="retry" :size="14" />
        </button>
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

    <!-- Camera controls (#36): one panel per wall, opened from the single toolbar trigger.
         It covers the PTZ pad and physical power; the tile's stop button still only stops
         local playback. -->
    <CameraControlsPanel
      v-if="device && store.state.cameraControls.slot === index"
      :device="device"
      :tile-index="index"
    />
  </article>
</template>
