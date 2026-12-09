<script setup lang="ts">
/** Settings: local-only preferences, picker-only directories, privacy notice. */
import { computed, ref } from "vue";

import Icon from "../components/Icon.vue";
import { useAppStore } from "../stores/context";
import type { MessageKey } from "../i18n/locales";

const store = useAppStore();
/** C16f: the privacy notice must describe the live account path, not the demo one. */
const privacyKey = computed<MessageKey>(() =>
  store.state.about?.dataSource === "mock" ? "settings.privacyText.mock" : "settings.privacyText",
);

// ---------------------------------------------------------------- C17 playback diagnostics
/** Redacted lines of `player-diagnostics.log` (the same lines a support hand-over needs). */
const diagnosticLines = ref<string[]>([]);
const diagnosticsBusy = ref(false);
const diagnosticsMessage = ref<string | null>(null);
const diagnosticsCopied = ref(false);

/** The preview stays small; copy always uses the full (bounded) tail. */
const previewLines = computed(() => diagnosticLines.value.slice(-20).join("\n"));

async function readDiagnostics(): Promise<void> {
  diagnosticsBusy.value = true;
  diagnosticsMessage.value = null;
  try {
    const result = await store.ipc.call("player_diagnostics", {});
    diagnosticLines.value = result.lines;
    if (result.lines.length === 0) diagnosticsMessage.value = store.t("settings.diagnosticsEmpty");
  } catch {
    diagnosticsMessage.value = store.t("settings.diagnosticsFailed");
  } finally {
    diagnosticsBusy.value = false;
  }
}

async function copyDiagnostics(): Promise<void> {
  if (diagnosticLines.value.length === 0) await readDiagnostics();
  if (diagnosticLines.value.length === 0) return;
  try {
    await navigator.clipboard.writeText(diagnosticLines.value.join("\n"));
    diagnosticsCopied.value = true;
    diagnosticsMessage.value = store.t("settings.diagnosticsCopied");
  } catch {
    diagnosticsCopied.value = false;
    diagnosticsMessage.value = store.t("settings.diagnosticsCopyFailed");
  }
}
</script>

<template>
  <section class="page settings" data-testid="settings-view">
    <header class="page__head">
      <div>
        <h2>{{ store.t('settings.title') }}</h2>
        <p class="page__sub">{{ store.t('settings.subtitle') }}</p>
      </div>
      <button type="button" class="btn btn--outline btn--small" data-testid="settings-reset" @click="store.updateSettings({ zoomPercent: 100, theme: 'dark', locale: 'zh_cn' })">
        {{ store.t('settings.reset') }}
      </button>
    </header>

    <div class="cards">
      <section class="card">
        <h3><Icon name="globe" :size="15" /> {{ store.t('settings.language') }}</h3>
        <div class="segmented" role="group" :aria-label="store.t('settings.language')">
          <button
            type="button"
            class="seg"
            :class="{ 'seg--active': store.state.settings.locale === 'zh_cn' }"
            :aria-pressed="store.state.settings.locale === 'zh_cn'"
            data-testid="locale-zh_cn"
            @click="store.setLocale('zh_cn')"
          >
            中文（默认）
          </button>
          <button
            type="button"
            class="seg"
            :class="{ 'seg--active': store.state.settings.locale === 'en_us' }"
            :aria-pressed="store.state.settings.locale === 'en_us'"
            data-testid="locale-en_us"
            @click="store.setLocale('en_us')"
          >
            English
          </button>
        </div>
        <p class="card__hint">{{ store.t('settings.languageHint') }}</p>

        <h3 class="card__subhead"><Icon name="eye" :size="15" /> {{ store.t('settings.theme') }}</h3>
        <div class="segmented" role="group" :aria-label="store.t('settings.theme')">
          <button
            type="button"
            class="seg"
            :class="{ 'seg--active': store.state.settings.theme === 'dark' }"
            :aria-pressed="store.state.settings.theme === 'dark'"
            data-testid="theme-dark"
            @click="store.setTheme('dark')"
          >
            {{ store.t('settings.themeDark') }}
          </button>
          <button
            type="button"
            class="seg"
            :class="{ 'seg--active': store.state.settings.theme === 'light' }"
            :aria-pressed="store.state.settings.theme === 'light'"
            data-testid="theme-light"
            @click="store.setTheme('light')"
          >
            {{ store.t('settings.themeLight') }}
          </button>
        </div>
      </section>

      <section class="card">
        <h3><Icon name="monitor" :size="15" /> {{ store.t('grid.title') }} / {{ store.t('engine.title') }}</h3>

        <button
          type="button"
          class="row-toggle"
          role="switch"
          :aria-checked="store.state.settings.defaultMuted"
          data-testid="toggle-default-muted"
          @click="store.updateSettings({ defaultMuted: !store.state.settings.defaultMuted })"
        >
          <span class="row-toggle__text">
            <strong>{{ store.t('settings.defaultMute') }}</strong>
            <span>{{ store.t('settings.defaultMuteHint') }}</span>
          </span>
          <span class="toggle__track" :class="{ 'toggle__track--on': store.state.settings.defaultMuted }" aria-hidden="true">
            <span class="toggle__thumb" />
          </span>
        </button>

        <button
          type="button"
          class="row-toggle"
          role="switch"
          :aria-checked="store.state.settings.autoLayout"
          data-testid="toggle-auto-layout"
          @click="store.setAutoLayout(!store.state.settings.autoLayout)"
        >
          <span class="row-toggle__text">
            <strong>{{ store.t('settings.autoLayout') }}</strong>
            <span>{{ store.t('settings.autoLayoutHint') }}</span>
          </span>
          <span class="toggle__track" :class="{ 'toggle__track--on': store.state.settings.autoLayout }" aria-hidden="true">
            <span class="toggle__thumb" />
          </span>
        </button>

        <button
          type="button"
          class="row-toggle"
          role="switch"
          :aria-checked="store.state.settings.rememberLayout"
          data-testid="toggle-remember-layout"
          @click="store.updateSettings({ rememberLayout: !store.state.settings.rememberLayout })"
        >
          <span class="row-toggle__text">
            <strong>{{ store.t('settings.rememberLayout') }}</strong>
            <span>{{ store.t('settings.rememberLayoutHint') }}</span>
          </span>
          <span class="toggle__track" :class="{ 'toggle__track--on': store.state.settings.rememberLayout }" aria-hidden="true">
            <span class="toggle__thumb" />
          </span>
        </button>

        <div class="row-zoom">
          <span>{{ store.t('settings.zoom') }}</span>
          <div class="zoom">
            <button type="button" class="btn btn--icon" data-testid="settings-zoom-out" :aria-label="store.t('action.zoomOut')" @click="store.zoomBy(-10)">
              <Icon name="minus" :size="13" />
            </button>
            <span class="zoom__value" data-testid="settings-zoom-value">{{ store.state.settings.zoomPercent }}%</span>
            <button type="button" class="btn btn--icon" data-testid="settings-zoom-in" :aria-label="store.t('action.zoomIn')" @click="store.zoomBy(10)">
              <Icon name="plus" :size="13" />
            </button>
          </div>
          <p class="card__hint">{{ store.t('settings.zoomHint') }}</p>
        </div>
      </section>

      <section class="card">
        <h3><Icon name="folder" :size="15" /> {{ store.t('settings.dirs') }}</h3>
        <div class="dir-row">
          <div class="dir-row__text">
            <strong>{{ store.t('settings.snapshotDir') }}</strong>
            <code data-testid="snapshot-dir">{{ store.state.settings.snapshotDir ?? store.t('settings.notChosen') }}</code>
          </div>
          <button type="button" class="btn btn--outline btn--small" data-testid="pick-snapshot" @click="store.pickDir('snapshot')">
            <Icon name="folder" :size="13" /> {{ store.t('settings.chooseDir') }}
          </button>
        </div>
        <div class="dir-row">
          <div class="dir-row__text">
            <strong>{{ store.t('settings.recordingDir') }}</strong>
            <code data-testid="recording-dir">{{ store.state.settings.recordingDir ?? store.t('settings.notChosen') }}</code>
          </div>
          <button type="button" class="btn btn--outline btn--small" data-testid="pick-recording" @click="store.pickDir('recording')">
            <Icon name="folder" :size="13" /> {{ store.t('settings.chooseDir') }}
          </button>
        </div>
        <p class="card__hint">{{ store.t('settings.dirHint') }}</p>
        <div class="dir-row">
          <div class="dir-row__text">
            <strong>{{ store.t('settings.retention') }}</strong>
            <span data-testid="retention-off">{{ store.t('settings.retentionHint') }}</span>
          </div>
        </div>
        <p class="card__hint" data-testid="recording-budget">{{ store.t('settings.recordingBudget') }}</p>
      </section>

      <section class="card" data-testid="diagnostics-card">
        <h3><Icon name="warning" :size="15" /> {{ store.t('settings.diagnostics') }}</h3>
        <p class="card__hint">{{ store.t('settings.diagnosticsHint') }}</p>
        <div class="dir-row">
          <div class="dir-row__text">
            <strong>{{ store.t('settings.diagnosticsPreviewHint', { count: diagnosticLines.length }) }}</strong>
          </div>
          <button
            type="button"
            class="btn btn--outline btn--small"
            data-testid="diagnostics-read"
            :disabled="diagnosticsBusy"
            @click="readDiagnostics"
          >
            <Icon name="refresh" :size="13" /> {{ store.t('settings.diagnosticsRefresh') }}
          </button>
          <button
            type="button"
            class="btn btn--small btn--outline"
            data-testid="diagnostics-copy"
            :disabled="diagnosticsBusy"
            @click="copyDiagnostics"
          >
            <Icon name="retry" :size="13" /> {{ store.t('settings.diagnosticsCopy') }}
          </button>
        </div>
        <pre v-if="previewLines" class="card__hint" data-testid="diagnostics-preview">{{ previewLines }}</pre>
        <p v-if="diagnosticsMessage" class="card__hint" data-testid="diagnostics-message">{{ diagnosticsMessage }}</p>
      </section>

      <section class="card card--privacy">
        <h3><Icon name="shield" :size="15" /> {{ store.t('settings.privacy') }}</h3>
        <p>{{ store.t(privacyKey) }}</p>
        <p class="card__hint">{{ store.t('settings.storageNote') }}</p>
      </section>
    </div>
  </section>
</template>
