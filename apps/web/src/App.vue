<script setup lang="ts">
/**
 * Application shell: top bar (identity/nav/engine), device rail, view switch, banners,
 * toasts, status bar and the keyboard map. Chrome is hidden in immersive mode; Esc always
 * leaves tile fullscreen → immersive → app fullscreen → Live, in that order (no trap).
 */
import { computed, onBeforeUnmount, onMounted, watch } from "vue";

import Icon from "./components/Icon.vue";
import DeviceRail from "./components/DeviceRail.vue";
import GridToolbar from "./components/GridToolbar.vue";
import CameraGrid from "./components/CameraGrid.vue";
import BannerBar from "./components/BannerBar.vue";
import ToastStack from "./components/ToastStack.vue";
import StatusBar from "./components/StatusBar.vue";
import SdDrawer from "./components/SdDrawer.vue";
import SettingsView from "./views/SettingsView.vue";
import AboutView from "./views/AboutView.vue";
import LoginView from "./views/LoginView.vue";
import HomeStateView from "./views/HomeStateView.vue";
import { useAppStore } from "./stores/context";
import { focusTile, resolveShortcut } from "./lib/keyboard";
import type { BannerState } from "./stores/app";
import { deferred16GridEnabled } from "./config/features";

const store = useAppStore();

const mockSource = computed(() => store.state.about?.dataSource === "mock");
const tauriShell = computed(() => store.state.tauriShell);
const engineDotClass = computed(() => {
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

function onKeydown(event: KeyboardEvent): void {
  const action = resolveShortcut(event);
  if (!action) return;
  event.preventDefault();
  switch (action.type) {
    case "grid":
      // 16-up is deferred: Ctrl/Cmd+4 is inert in a default build.
      if (action.grid === "sixteen" && !deferred16GridEnabled()) break;
      void store.setGrid(action.grid);
      break;
    case "focus":
      if (store.state.view === "live") focusTile(action.index);
      break;
    case "fullscreen":
      void store.toggleAppFullscreen();
      break;
    case "escape":
      if (store.state.shortcutsVisible) store.toggleShortcuts();
      else if (store.state.tileFullscreenSlot !== null) store.setTileFullscreen(null);
      else if (store.state.immersive) store.toggleImmersive();
      else if (store.state.appFullscreen) void store.toggleAppFullscreen();
      else if (store.state.view !== "live") store.setView("live");
      break;
    case "zoom":
      void store.zoomBy(action.delta);
      break;
    case "zoom_reset":
      void store.resetZoom();
      break;
    case "settings":
      store.setView("settings");
      break;
    case "immersive":
      store.toggleImmersive();
      break;
    case "help":
      store.toggleShortcuts();
      break;
  }
}

function onBannerAction(action: NonNullable<BannerState["action"]>["action"]): void {
  switch (action) {
    case "retry_engine":
    case "refresh_engine":
      void store.refreshEngine();
      break;
    case "retry_devices":
      void store.refreshDevices();
      break;
    case "relogin":
      void store.relogin();
      break;
  }
}

watch(
  () => store.state.settings.theme,
  (theme) => {
    document.documentElement.dataset.theme = theme;
  },
  { immediate: true },
);

onMounted(() => {
  window.addEventListener("keydown", onKeydown);
});

onBeforeUnmount(() => {
  window.removeEventListener("keydown", onKeydown);
  store.dispose();
});

const shortcuts = computed(() => [
  { key: "F11 / Esc", label: store.t("shortcuts.fullscreen") },
  deferred16GridEnabled()
    ? { key: "Ctrl/Cmd + 1–4", label: store.t("shortcuts.grid16") }
    : { key: "Ctrl/Cmd + 1–3", label: store.t("shortcuts.grid") },
  { key: "1–9", label: store.t("shortcuts.focus") },
  { key: "Ctrl/Cmd + +/−", label: store.t("shortcuts.zoom") },
  { key: "Ctrl/Cmd + ,", label: store.t("shortcuts.settings") },
  { key: "H", label: store.t("shortcuts.immersive") },
  { key: "?", label: store.t("shortcuts.help") },
  { key: "Esc", label: store.t("shortcuts.esc") },
]);
</script>

<template>
  <div
    class="app"
    :class="{ 'app--immersive': store.state.immersive }"
    :data-theme="store.state.settings.theme"
    :style="{ zoom: `${store.state.settings.zoomPercent}%` }"
  >
    <header v-if="!store.state.immersive" class="topbar">
      <div class="brand">
        <span class="brand-mark" aria-hidden="true"><Icon name="camera" :size="17" /></span>
        <div class="brand__text">
          <strong>{{ store.t('app.name') }}</strong>
          <span class="brand__tagline">{{ store.t('app.tagline') }}</span>
        </div>
        <span v-if="mockSource" class="chip chip--warn" data-testid="mock-badge">
          <Icon name="eye" :size="11" /> {{ store.t('app.mockBadge') }}
        </span>
        <span v-if="tauriShell" class="chip">Tauri shell</span>
      </div>

      <nav class="tabs" :aria-label="store.t('app.name')">
        <button
          type="button"
          class="tab"
          :class="{ 'tab--active': store.state.view === 'live' }"
          data-testid="nav-live"
          :aria-current="store.state.view === 'live' ? 'page' : undefined"
          @click="store.setView('live')"
        >
          {{ store.t('nav.live') }}
        </button>
        <button
          type="button"
          class="tab"
          :class="{ 'tab--active': store.state.view === 'settings' }"
          data-testid="nav-settings"
          :aria-current="store.state.view === 'settings' ? 'page' : undefined"
          @click="store.setView('settings')"
        >
          {{ store.t('nav.settings') }}
        </button>
        <button
          type="button"
          class="tab"
          :class="{ 'tab--active': store.state.view === 'about' }"
          data-testid="nav-about"
          :aria-current="store.state.view === 'about' ? 'page' : undefined"
          @click="store.setView('about')"
        >
          {{ store.t('nav.about') }}
        </button>
      </nav>

      <div class="topbar__actions">
        <span class="engine-pill" :data-testid="`engine-pill-${store.state.engine.state}`" :title="store.t('a11y.engineStatus')">
          <span class="dot" :class="engineDotClass" aria-hidden="true" />
          {{ store.t('engine.title') }} · {{ store.t(store.engineLabelKey.value) }}
        </span>
        <button
          type="button"
          class="btn btn--icon"
          data-testid="immersive-toggle"
          :aria-pressed="store.state.immersive"
          :aria-label="store.t('nav.immersive')"
          :title="store.t('nav.immersive')"
          @click="store.toggleImmersive()"
        >
          <Icon name="focus" :size="15" />
        </button>
        <button
          type="button"
          class="btn btn--icon"
          data-testid="shortcuts-toggle"
          :aria-pressed="store.state.shortcutsVisible"
          :aria-label="store.t('shortcuts.title')"
          :title="store.t('shortcuts.title')"
          @click="store.toggleShortcuts()"
        >
          <Icon name="key" :size="15" />
        </button>
      </div>
    </header>

    <div class="workspace">
      <DeviceRail v-if="store.state.view === 'live' && !store.state.immersive && !store.loginRequired.value" />

      <main class="main">
        <BannerBar
          :banners="store.banners.value"
          @action="onBannerAction"
          @dismiss="store.dismissBanner"
        />

        <!-- C16: a live build without a signed-in account shows the QR login panel instead
             of an empty grid; the synthetic mock build never sets `loginRequired`. -->
        <LoginView v-if="store.loginRequired.value" />
        <template v-else-if="store.state.view === 'live'">
          <!-- C16d: the Live view renders the state the store selected, so every state in
               `liveState` is reachable and visible:
                 * `loading` — nothing loaded yet: a real loading state (R2), not an empty grid;
                 * `empty`/`error` — a styled panel explaining the situation;
                 * `grid` — the wall. A *refresh* failure keeps this branch up (R1) and is
                   reported by the dismissible banner above instead. -->
          <HomeStateView
            v-if="store.liveState.value === 'loading' || store.liveState.value === 'empty' || store.liveState.value === 'error'"
          />
          <template v-else>
            <GridToolbar />
            <CameraGrid />
          </template>
        </template>
        <SettingsView v-else-if="store.state.view === 'settings'" />
        <AboutView v-else />
      </main>
    </div>

    <StatusBar v-if="!store.state.immersive" />
    <SdDrawer v-if="store.state.sd.open" />
    <ToastStack :toasts="store.state.toasts" @dismiss="store.dismissToast" />

    <div
      v-if="store.state.shortcutsVisible"
      class="modal"
      role="dialog"
      aria-modal="true"
      :aria-label="store.t('shortcuts.title')"
      data-testid="shortcuts-dialog"
      @click.self="store.toggleShortcuts()"
    >
      <div class="modal__panel">
        <header class="modal__head">
          <h3>{{ store.t('shortcuts.title') }}</h3>
          <button
            type="button"
            class="btn btn--icon btn--ghost"
            data-testid="shortcuts-close"
            :aria-label="store.t('action.close')"
            @click="store.toggleShortcuts()"
          >
            <Icon name="close" :size="14" />
          </button>
        </header>
        <dl class="shortcuts">
          <template v-for="shortcut in shortcuts" :key="shortcut.key">
            <dt><kbd>{{ shortcut.key }}</kbd></dt>
            <dd>{{ shortcut.label }}</dd>
          </template>
        </dl>
      </div>
    </div>
  </div>
</template>
