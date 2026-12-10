<script setup lang="ts">
/**
 * Camera controls panel (#36).
 *
 * One panel covers both physical capabilities the core exposes for a tile:
 *
 *  * a discrete PTZ pad (up/down/left/right + stop) for PTZ-capable cameras;
 *  * an explicit power on/off action for the physical device.
 *
 * It is opened from the tile toolbar's single camera-controls trigger. The panel never
 * invents state: a power acknowledgement is shown as "request accepted", not as the camera
 * being on; an uncertain outcome says the result is unconfirmed; refusals (stale session,
 * shared device, fixed lens) are localized from the typed IPC error. Powering a camera off
 * asks for confirmation first.
 */
import { computed, onBeforeUnmount, onMounted, ref } from "vue";

import Icon from "./Icon.vue";
import { useAppStore } from "../stores/context";
import type { CameraDirection } from "../stores/app";
import type { Device } from "../ipc/types";

const props = defineProps<{ device: Device; tileIndex: number }>();
const store = useAppStore();

const panel = ref<HTMLElement | null>(null);
const confirmingPowerOff = ref(false);

const ptzCapable = computed(() => props.device.capabilities.ptz);
const busy = computed(() => store.state.cameraControls.busy);
const error = computed(() => store.state.cameraControls.error);

const DIRECTIONS: readonly {
  direction: CameraDirection;
  labelKey:
    | "cameraControls.up"
    | "cameraControls.down"
    | "cameraControls.left"
    | "cameraControls.right";
  icon: "up" | "down" | "left" | "right";
}[] = [
  { direction: "up", labelKey: "cameraControls.up", icon: "up" },
  { direction: "left", labelKey: "cameraControls.left", icon: "left" },
  { direction: "right", labelKey: "cameraControls.right", icon: "right" },
  { direction: "down", labelKey: "cameraControls.down", icon: "down" },
];

function step(direction: CameraDirection): void {
  if (busy.value) return;
  void store.cameraPtz(props.tileIndex, direction);
}

function requestPowerOff(): void {
  if (busy.value) return;
  confirmingPowerOff.value = true;
}

function cancelPowerOff(): void {
  confirmingPowerOff.value = false;
}

function confirmPowerOff(): void {
  confirmingPowerOff.value = false;
  void store.cameraPower(props.tileIndex, false);
}

function powerOn(): void {
  if (busy.value) return;
  void store.cameraPower(props.tileIndex, true);
}

function close(): void {
  store.closeCameraControls();
}

function onKeydown(event: KeyboardEvent): void {
  if (event.key === "Escape") {
    event.stopPropagation();
    close();
  }
}

onMounted(() => {
  // Keyboard reachable: focus moves into the panel when it opens, and Escape closes it.
  panel.value?.focus();
  panel.value?.addEventListener("keydown", onKeydown);
});

onBeforeUnmount(() => {
  panel.value?.removeEventListener("keydown", onKeydown);
});
</script>

<template>
  <section
    ref="panel"
    class="camera-controls"
    role="dialog"
    aria-modal="false"
    tabindex="-1"
    :aria-label="store.t('cameraControls.title', { name: device.name })"
    :data-testid="`camera-controls-panel-${tileIndex}`"
  >
    <header class="camera-controls__head">
      <span class="camera-controls__title">{{ store.t('cameraControls.title', { name: device.name }) }}</span>
      <button
        type="button"
        class="cap-btn"
        :data-testid="`camera-controls-close-${tileIndex}`"
        :aria-label="store.t('cameraControls.close')"
        :title="store.t('cameraControls.close')"
        @click="close"
      >
        <Icon name="close" :size="13" />
      </button>
    </header>

    <p v-if="!ptzCapable" class="camera-controls__hint" :data-testid="`camera-controls-power-only-${tileIndex}`">
      {{ store.t('cameraControls.powerOnly') }}
    </p>

    <div
      v-else
      class="camera-controls__pad"
      role="group"
      :aria-label="store.t('cameraControls.directions')"
    >
      <button
        v-for="entry in DIRECTIONS"
        :key="entry.direction"
        type="button"
        class="cap-btn camera-controls__step"
        :class="`camera-controls__step--${entry.direction}`"
        :data-testid="`camera-controls-${entry.direction}-${tileIndex}`"
        :aria-label="store.t(entry.labelKey)"
        :title="store.t(entry.labelKey)"
        :disabled="busy"
        @click="step(entry.direction)"
      >
        <Icon name="ptz" :size="14" />
      </button>
      <button
        type="button"
        class="cap-btn camera-controls__stop"
        :data-testid="`camera-controls-stop-${tileIndex}`"
        :aria-label="store.t('cameraControls.stop')"
        :title="store.t('cameraControls.stop')"
        :disabled="busy"
        @click="step('stop')"
      >
        <Icon name="stop" :size="14" />
      </button>
    </div>

    <div class="camera-controls__power" role="group" :aria-label="store.t('cameraControls.power')">
      <span class="camera-controls__power-label">{{ store.t('cameraControls.power') }}</span>
      <button
        type="button"
        class="btn btn--small btn--outline"
        :data-testid="`camera-power-on-${tileIndex}`"
        :disabled="busy"
        @click="powerOn"
      >
        {{ store.t('cameraControls.powerOn') }}
      </button>
      <button
        type="button"
        class="btn btn--small btn--outline"
        :data-testid="`camera-power-off-${tileIndex}`"
        :disabled="busy"
        @click="requestPowerOff"
      >
        {{ store.t('cameraControls.powerOff') }}
      </button>
    </div>

    <div
      v-if="confirmingPowerOff"
      class="camera-controls__confirm"
      role="alertdialog"
      :aria-label="store.t('cameraControls.powerOffConfirm')"
      :data-testid="`camera-power-off-confirm-${tileIndex}`"
    >
      <p>{{ store.t('cameraControls.powerOffConfirm') }}</p>
      <button
        type="button"
        class="btn btn--small btn--danger"
        :data-testid="`camera-power-off-confirm-yes-${tileIndex}`"
        @click="confirmPowerOff"
      >
        {{ store.t('cameraControls.confirm') }}
      </button>
      <button
        type="button"
        class="btn btn--small btn--outline"
        :data-testid="`camera-power-off-confirm-cancel-${tileIndex}`"
        @click="cancelPowerOff"
      >
        {{ store.t('cameraControls.cancel') }}
      </button>
    </div>

    <p v-if="busy" class="camera-controls__status" role="status" :data-testid="`camera-controls-busy-${tileIndex}`">
      {{ store.t('cameraControls.inProgress') }}
    </p>
    <p
      v-if="error"
      class="camera-controls__error"
      role="alert"
      :data-testid="`camera-controls-error-${tileIndex}`"
    >
      {{ error }}
    </p>
    <p class="camera-controls__hint">{{ store.t('cameraControls.ackOnly') }}</p>
  </section>
</template>
