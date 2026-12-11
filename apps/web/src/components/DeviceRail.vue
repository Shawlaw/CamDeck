<script setup lang="ts">
/** Left device rail: account card, device states, capability icons, refresh/actions. */
import { computed, nextTick, ref } from "vue";

import Icon from "./Icon.vue";
import type { IconName } from "./icons";
import { useAppStore } from "../stores/context";
import type { Device, Region } from "../ipc/types";
import type { MessageKey } from "../i18n/locales";

const store = useAppStore();
const menuOpen = ref(false);
const railRoot = ref<HTMLElement | null>(null);

/**
 * C25: manual camera ordering.
 *
 * The pointer path is HTML5 drag and drop of the whole row; the handle exists so the same
 * operation is reachable from the keyboard. After every move the new position is written to
 * a polite live region, so a screen reader announces it without moving focus.
 */
const reorderHintId = "device-reorder-hint";
const dragDeviceId = ref<string | null>(null);
const dragOverId = ref<string | null>(null);
const announcement = ref("");

function announcePosition(deviceId: string): void {
  const index = store.state.devices.findIndex((device) => device.id === deviceId);
  if (index < 0) return;
  announcement.value = store.t("deviceList.reorderAnnounce", {
    index: index + 1,
    count: store.state.devices.length,
  });
}

function beginDrag(event: DragEvent, device: Device): void {
  dragDeviceId.value = device.id;
  dragOverId.value = null;
  if (event.dataTransfer) {
    event.dataTransfer.effectAllowed = "move";
    // C25/O8: never expose the device id through the system drag payload — it can be
    // dropped into another application. The drop path uses the in-page `dragDeviceId`; the
    // payload is only a non-identifying marker.
    event.dataTransfer.setData("text/plain", "camdeck-device");
  }
}

function dragOver(event: DragEvent, device: Device): void {
  if (!dragDeviceId.value) return;
  // A row only becomes a drop target while a row is being dragged.
  event.preventDefault();
  if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
  dragOverId.value = device.id;
}

function endDrag(): void {
  dragDeviceId.value = null;
  dragOverId.value = null;
}

async function dropOn(event: DragEvent, device: Device): Promise<void> {
  event.preventDefault();
  const dragged = dragDeviceId.value;
  endDrag();
  if (!dragged || dragged === device.id) return;
  const from = store.state.devices.findIndex((entry) => entry.id === dragged);
  const target = store.state.devices.findIndex((entry) => entry.id === device.id);
  if (from < 0 || target < 0 || from === target) return;
  const kept = await store.moveDevice(dragged, target);
  if (kept) announcePosition(dragged);
}

/** Keyboard equivalent of dropping the row one place up or down. */
async function moveWithKeyboard(device: Device, delta: -1 | 1): Promise<void> {
  const from = store.state.devices.findIndex((entry) => entry.id === device.id);
  if (from < 0) return;
  const target = from + delta;
  if (target < 0 || target >= store.state.devices.length) return;
  // C25/P3: do not wait for the IPC save before handling focus. The optimistic reorder has
  // already run synchronously; let Vue move the keyed row, then restore focus only if that
  // move lost it — never steal focus from a control the user tabbed/clicked to meanwhile.
  void store
    .moveDevice(device.id, target)
    .then((kept) => {
      if (kept) announcePosition(device.id);
    })
    .catch(() => undefined);
  await nextTick();
  const handle = railRoot.value?.querySelector<HTMLElement>(
    `[data-testid="device-drag-${device.id}"]`,
  );
  if (!handle) return;
  const active = document.activeElement;
  if (active === null || active === document.body || active === handle) {
    handle.focus();
  }
}

/**
 * C16f: the real account has no display name (the QR login returns only the user id), so the
 * chip must derive its signed-in state from `authState` instead of rendering an empty name as
 * "未登录" while devices are loaded. The account id itself is never shown. The count is the
 * addressable camera-view count (a dual-lens camera contributes two slots), not a physical
 * camera count.
 */
const signedIn = computed(() => store.state.account?.authState === "valid");
const initial = computed(() => {
  const name = store.state.account?.displayName ?? "";
  if (name.length > 0) return name.slice(0, 1).toUpperCase();
  return signedIn.value ? "米" : "?";
});
const accountName = computed(() => {
  const name = store.state.account?.displayName ?? "";
  if (name.length > 0) return name;
  if (signedIn.value) return store.t("account.signedIn");
  if (store.state.account?.authState === "expired") return store.t("account.expired");
  return store.t("account.signedOut");
});
const regionKey = computed<MessageKey>(
  () => `account.region.${(store.state.account?.region ?? "cn") as Region}` as MessageKey,
);
const sharedDeviceCount = computed(() => store.state.account?.sharedDeviceCount ?? 0);
const mockSource = computed(() => store.state.about?.dataSource === "mock");
const privacyKey = computed<MessageKey>(() =>
  mockSource.value ? "settings.privacyText.mock" : "settings.privacyText",
);

const STATE_KEYS: Record<Device["state"], MessageKey> = {
  loading: "status.loading",
  online: "status.online",
  offline: "status.offline",
  error: "status.error",
};

interface CapabilityBadge {
  key: string;
  icon: IconName;
  labelKey: MessageKey;
}

function capabilityBadges(device: Device): CapabilityBadge[] {
  const badges: CapabilityBadge[] = [];
  if (device.capabilities.ptz) badges.push({ key: "ptz", icon: "ptz", labelKey: "deviceList.capability.ptz" });
  if (device.capabilities.dualLens)
    badges.push({ key: "dual", icon: "lens", labelKey: "deviceList.capability.dualLens" });
  if (device.capabilities.sdPlayback)
    badges.push({ key: "sd", icon: "sd", labelKey: "deviceList.capability.sd" });
  if (device.capabilities.audio)
    badges.push({ key: "audio", icon: "unmute", labelKey: "deviceList.capability.audio" });
  if (device.capabilities.h265)
    badges.push({ key: "h265", icon: "warning", labelKey: "deviceList.capability.h265" });
  return badges;
}

async function toggleDevice(device: Device): Promise<void> {
  const slot = store.state.layout.slots.indexOf(device.id);
  if (slot >= 0) await store.removeDevice(slot);
  else await store.addDevice(device.id);
}

async function switchAccount(accountId: string): Promise<void> {
  menuOpen.value = false;
  await store.switchAccount(accountId);
}

async function logout(): Promise<void> {
  menuOpen.value = false;
  await store.logout();
}
</script>

<template>
  <aside ref="railRoot" class="rail" :aria-label="store.t('a11y.deviceList')">
    <div class="rail__head">
      <div class="rail__title">
        <Icon name="camera" :size="15" />
        <h2>{{ store.t('deviceList.title') }}</h2>
        <span class="pill">{{ store.t('deviceList.count', { count: store.state.devices.length }) }}</span>
      </div>
      <button
        type="button"
        class="btn btn--icon"
        data-testid="refresh-devices"
        :disabled="store.state.devicePhase === 'loading'"
        :aria-label="store.t('action.refresh')"
        :title="store.t('action.refresh')"
        @click="store.refreshDevices()"
      >
        <Icon name="refresh" :class="{ spinning: store.state.devicePhase === 'loading' }" />
      </button>
    </div>

    <section v-if="store.state.account" class="account-card" data-testid="account-card">
      <div class="account-card__main">
        <span class="avatar" aria-hidden="true">{{ initial }}</span>
        <div class="account-card__text">
          <strong class="account-card__name" data-testid="account-name">{{ accountName }}</strong>
          <span class="account-card__meta" data-testid="account-meta">
            {{ store.t(regionKey) }}
            <template v-if="signedIn"> · {{ store.t('account.deviceCount', { count: store.state.devices.length }) }}</template>
            <template v-if="sharedDeviceCount > 0">
              · {{ store.t('account.sharedDevices', { count: sharedDeviceCount }) }}
            </template>
          </span>
          <span v-if="mockSource" class="account-card__demo">{{ store.t('account.demoHint') }}</span>
        </div>
        <button
          type="button"
          class="btn btn--icon"
          data-testid="account-menu-button"
          :aria-expanded="menuOpen"
          :aria-label="store.t('action.switchAccount')"
          @click="menuOpen = !menuOpen"
        >
          <Icon name="chevron-down" :size="14" />
        </button>
      </div>
      <div v-if="menuOpen" class="account-menu" role="menu" data-testid="account-menu">
        <template v-if="mockSource">
          <button
            type="button"
            role="menuitem"
            class="account-menu__item"
            data-testid="account-switch-demo-account-01"
            @click="switchAccount('demo-account-01')"
          >
            <Icon name="user" :size="14" /> Demo account 1
          </button>
          <button
            type="button"
            role="menuitem"
            class="account-menu__item"
            data-testid="account-switch-demo-account-02"
            @click="switchAccount('demo-account-02')"
          >
            <Icon name="user" :size="14" /> Demo account 2
          </button>
        </template>
        <p v-else class="account-menu__note">
          {{ store.t(signedIn ? 'account.signedInHint' : 'account.signedOutHint') }}
        </p>
        <button
          type="button"
          role="menuitem"
          class="account-menu__item account-menu__item--danger"
          data-testid="account-logout"
          @click="logout"
        >
          <Icon name="logout" :size="14" /> {{ store.t('action.logout') }}
        </button>
      </div>
    </section>

    <p
      v-if="store.state.devices.length > 0"
      :id="reorderHintId"
      class="rail__reorder-hint"
      data-testid="device-reorder-hint"
    >
      {{ store.t('deviceList.reorderHint') }}
    </p>

    <div class="rail__list" role="list">
      <div v-if="store.state.devicePhase === 'loading'" class="skeleton-list" data-testid="device-list-loading">
        <div v-for="index in 4" :key="index" class="skeleton" />
        <p class="rail__hint">{{ store.t('deviceList.loading') }}</p>
      </div>

      <!-- C16d R1: a failed *refresh* must not hide the devices the store still holds.
           The rail keeps listing them (so a playing camera stays visible and controllable)
           and the failure is reported once, in the banner above. The inline error block is
           only for the case where there is nothing to list. -->
      <div
        v-else-if="store.state.devicePhase === 'error' && store.state.devices.length === 0"
        class="rail__error"
        data-testid="device-list-error"
      >
        <Icon name="warning" :size="20" />
        <strong>{{ store.t('deviceList.error') }}</strong>
        <p>{{ store.state.deviceError ?? store.t('deviceList.errorHint') }}</p>
        <button type="button" class="btn btn--outline btn--small" data-testid="device-list-retry" @click="store.refreshDevices()">
          {{ store.t('action.retry') }}
        </button>
      </div>

      <template v-else-if="store.state.devices.length > 0">
        <div
          v-for="device in store.state.devices"
          :key="device.id"
          class="device"
          :class="[
            `device--${device.state}`,
            {
              'device--in-grid': store.inGrid.value.has(device.id),
              'device--dragging': dragDeviceId === device.id,
              'device--drop-target': dragOverId === device.id && dragDeviceId !== null && dragDeviceId !== device.id,
            },
          ]"
          role="listitem"
          draggable="true"
          @dragstart="beginDrag($event, device)"
          @dragover="dragOver($event, device)"
          @drop="dropOn($event, device)"
          @dragend="endDrag"
        >
          <div class="device__row">
            <button
              type="button"
              class="device__drag"
              :data-testid="`device-drag-${device.id}`"
              :aria-label="store.t('deviceList.reorderHandle')"
              :title="store.t('deviceList.reorderHandle')"
              :aria-describedby="reorderHintId"
              @keydown.up.prevent="moveWithKeyboard(device, -1)"
              @keydown.down.prevent="moveWithKeyboard(device, 1)"
            >
              <Icon name="grip" :size="14" />
            </button>
            <button
              type="button"
              class="device__main"
              :data-testid="`device-row-${device.id}`"
              :aria-pressed="store.inGrid.value.has(device.id)"
              :aria-label="`${device.name} · ${store.t(STATE_KEYS[device.state])}`"
              @click="toggleDevice(device)"
            >
              <span class="dot" :class="`dot--${device.state}`" aria-hidden="true" />
              <span class="device__text">
                <span class="device__name">{{ device.name }}</span>
                <span class="device__model">{{ device.model }}</span>
              </span>
              <span v-if="device.shared" class="badge badge--shared" :title="store.t('deviceList.sharedHint')">
                {{ store.t('deviceList.shared') }}
              </span>
              <span v-if="device.lensCount > 1" class="pill pill--tiny">
                {{ store.t('grid.tile.lensCount', { count: device.lensCount }) }}
              </span>
              <Icon v-if="store.inGrid.value.has(device.id)" name="check" :size="14" class="device__check" />
            </button>
          </div>
          <div class="device__meta">
            <span class="device__state">{{ store.t(STATE_KEYS[device.state]) }}</span>
            <span
              v-for="badge in capabilityBadges(device)"
              :key="badge.key"
              class="cap"
              :title="store.t(badge.labelKey)"
              :aria-label="store.t(badge.labelKey)"
            >
              <Icon :name="badge.icon" :size="12" />
            </span>
            <span class="device__spacer" />
            <button
              v-if="device.state !== 'online'"
              type="button"
              class="btn btn--tiny btn--ghost"
              :data-testid="`device-reconnect-${device.id}`"
              :title="store.t('deviceList.offlineHint')"
              @click="store.deviceReconnect(device.id)"
            >
              <Icon name="retry" :size="12" /> {{ store.t('action.retry') }}
            </button>
          </div>
        </div>
      </template>

      <!-- Nothing loaded and no failure: the honest empty state. -->
      <div v-else class="rail__empty" data-testid="device-list-empty">
        <Icon name="camera" :size="22" />
        <strong>{{ store.t('deviceList.empty') }}</strong>
        <p>{{ store.t('deviceList.emptyHint') }}</p>
      </div>
    </div>

    <div class="rail__foot">
      <Icon name="shield" :size="12" />
      <span data-testid="privacy-note">{{ store.t(privacyKey) }}</span>
    </div>

    <!-- C25: the keyboard reorder announcement. Always mounted, so updates are spoken. -->
    <p
      class="sr-only"
      aria-live="polite"
      aria-atomic="true"
      data-testid="device-order-announcement"
    >
      {{ announcement }}
    </p>
  </aside>
</template>
