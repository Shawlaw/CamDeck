<script setup lang="ts">
/**
 * C16 QR login panel.
 *
 * Shows the QR code served by the shell's own loopback server at
 * `/api/qr/<sessionId>.png` — the frozen CSP is `img-src 'self'`, so there is no `data:`
 * URI and no remote image. The owner scans it with the Xiaomi/Mi Home app; the panel polls
 * `account_qr_poll` until the session is confirmed, expires or fails.
 *
 * No token ever reaches this component: the core persists the session in the OS secret
 * store and only reports `{state, failure, account}`.
 */
import { computed } from "vue";

import Icon from "../components/Icon.vue";
import { useAppStore } from "../stores/context";

const store = useAppStore();

const phase = computed(() => store.state.login.phase);
const qrUrl = computed(() => store.state.login.qrUrl);
const failureText = computed(() => {
  const failure = store.state.login.failure;
  if (failure) return store.t(`login.failure_${failure}` as Parameters<typeof store.t>[0]);
  const code = store.state.login.errorCode;
  if (code === "cloud") return store.t("login.failure_cloud");
  if (code) return store.describeFailure({ code, detail: {} } as never);
  return store.t("login.failure_generic");
});
/**
 * C16c: the redacted, names-only confirm-payload detail (which expected fields were
 * present/missing). It never contains a token or account id; show it as a secondary line so
 * the owner can report the exact shape without leaking anything.
 */
const failureDetail = computed(() =>
  store.state.login.phase === "error" ? store.state.login.detail : null,
);
</script>

<template>
  <section class="login" data-testid="login-panel" :aria-label="store.t('login.title')">
    <div class="login__card">
      <header class="login__head">
        <h2>{{ store.t("login.title") }}</h2>
        <p class="login__hint">{{ store.t("login.hint") }}</p>
      </header>

      <div class="login__qr" data-testid="login-qr">
        <img
          v-if="qrUrl && (phase === 'waiting' || phase === 'starting')"
          :src="qrUrl"
          :alt="store.t('login.qrAlt')"
          width="240"
          height="240"
          decoding="async"
        />
        <div v-else class="login__qr-placeholder">
          <Icon :name="phase === 'confirmed' ? 'check' : 'camera'" :size="28" />
        </div>
      </div>

      <p class="login__status" data-testid="login-status">
        <template v-if="phase === 'starting'">{{ store.t("login.starting") }}</template>
        <template v-else-if="phase === 'waiting'">{{ store.t("login.waiting") }}</template>
        <template v-else-if="phase === 'confirmed'">{{ store.t("login.confirmed") }}</template>
        <template v-else-if="phase === 'error'">{{ failureText }}</template>
        <template v-else>{{ store.t("login.idle") }}</template>
      </p>

      <p
        v-if="failureDetail"
        class="login__detail"
        data-testid="login-detail"
        :aria-label="store.t('login.detailLabel')"
      >
        {{ store.t("login.detailLabel") }} <code>{{ failureDetail }}</code>
      </p>

      <div class="login__actions">
        <button
          v-if="phase !== 'waiting' && phase !== 'starting'"
          type="button"
          class="btn btn--primary"
          data-testid="login-retry"
          @click="store.startLogin()"
        >
          <Icon name="refresh" :size="14" /> {{ store.t("login.showQr") }}
        </button>
        <button
          v-else
          type="button"
          class="btn btn--ghost"
          data-testid="login-cancel"
          @click="store.cancelLogin()"
        >
          {{ store.t("action.cancel") }}
        </button>
      </div>

      <p class="login__foot">{{ store.t("login.footnote") }}</p>
    </div>
  </section>
</template>
