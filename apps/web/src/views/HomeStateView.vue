<script setup lang="ts">
/**
 * C16d: styled Live-view content states.
 *
 * Why this exists: after the owner's real login succeeded, the device list was empty (and
 * the stylesheet had failed to load), so the Live view rendered an empty 4-up grid of
 * placeholders plus raw chrome — indistinguishable from a broken page. A signed-in account
 * with no cameras is a *normal* state, and a refused device list is an *actionable* one;
 * neither should ever look like a crash.
 *
 * The component only renders content for `empty` and `error`; `login`, `loading` and `grid`
 * are the existing views. Every string is localized and every action is a real command:
 * `retry` re-runs the device list, `signOut` uses the same `account_logout` path the rail
 * uses. The cloud business code is shown when present so the owner can report the exact
 * number; the diagnostics log already has the same value without any secret.
 */
import { computed } from "vue";

import Icon from "../components/Icon.vue";
import { useAppStore } from "../stores/context";

const store = useAppStore();

const state = computed(() => store.liveState.value);
const failure = computed(() => store.state.deviceFailure);

const code = computed(() => failure.value?.cloudCode ?? null);
const message = computed(() => failure.value?.message ?? null);
const busy = computed(() => store.state.devicePhase === "loading");

/**
 * The action the failure needs, derived from the fine-grained cloud class.
 *
 * `rejected` alone is a dead end: a stale stored token, a region/permission refusal and a
 * business refusal all arrive that way but need different responses. The backend now sends
 * `cloudClass`, so the panel can lead with the action that actually helps. Unknown classes
 * fall back to "retry first", which is always safe.
 */
type ErrorAction = "reauth" | "check_region" | "report" | "retry";
const errorAction = computed<ErrorAction>(() => {
  switch (failure.value?.cloudClass) {
    case "invalid_credentials":
    case "auth_expired":
      return "reauth";
    case "permission_denied":
      return "check_region";
    case "rejected":
      return "report";
    default:
      return "retry";
  }
});

/** Whether the panel should lead with "sign in again" instead of a plain retry. */
const needsReauth = computed(() => errorAction.value === "reauth");

const guidanceKey = computed(() => {
  switch (errorAction.value) {
    case "reauth":
      return "home.errorReauthHint" as const;
    case "check_region":
      return "home.errorRegionHint" as const;
    case "report":
      return "home.errorReportHint" as const;
    default:
      return "home.errorRetryHint" as const;
  }
});

/** The account signed in but has no cameras: refresh, or sign out and pair them. */
const showEmpty = computed(() => state.value === "empty");
const showError = computed(() => state.value === "error");
/**
 * C16d R2: the first device list is still in flight.
 *
 * Before this, `liveState === "loading"` was computed but nothing rendered it: the grid plus
 * four placeholder cells appeared instead, so `home.loading` was dead copy and the
 * documented state did not exist. This branch makes the state machine honest.
 */
const showLoading = computed(() => state.value === "loading");

async function retry(): Promise<void> {
  await store.refreshDevices();
}

async function signOut(): Promise<void> {
  await store.logout();
}
</script>

<template>
  <!-- C16d R2: a real first-load state (the grid is not rendered while nothing is loaded). -->
  <section
    v-if="showLoading"
    class="homestate homestate--loading"
    data-testid="home-loading"
    :aria-label="store.t('home.loading')"
    role="status"
    aria-busy="true"
  >
    <header class="homestate__head">
      <span class="homestate__icon homestate__icon--loading">
        <Icon name="refresh" :size="26" class="spinning" />
      </span>
      <div class="homestate__titles">
        <h2 class="homestate__title" data-testid="home-title">{{ store.t('home.loading') }}</h2>
        <p class="homestate__body" data-testid="home-body">{{ store.t('home.loadingHint') }}</p>
      </div>
    </header>
  </section>

  <section
    v-else-if="showEmpty || showError"
    class="homestate"
    :class="showError ? 'homestate--error' : 'homestate--empty'"
    :data-testid="showError ? 'home-error' : 'home-empty'"
    :aria-label="showError ? store.t('home.errorTitle') : store.t('home.emptyTitle')"
    role="status"
  >
    <header class="homestate__head">
      <span class="homestate__icon" :class="showError ? 'homestate__icon--error' : 'homestate__icon--empty'">
        <Icon :name="showError ? 'warning' : 'camera'" :size="26" />
      </span>
      <div class="homestate__titles">
        <h2 class="homestate__title" data-testid="home-title">
          {{ showError ? store.t('home.errorTitle') : store.t('home.emptyTitle') }}
        </h2>
        <p class="homestate__body" data-testid="home-body">
          {{ showError ? store.t('home.errorBody') : store.t('home.emptyBody') }}
        </p>
      </div>
    </header>

    <!-- The refusal evidence: the number is why this is actionable instead of generic. -->
    <dl v-if="showError" class="homestate__evidence" data-testid="home-evidence">
      <div v-if="code !== null" class="homestate__row">
        <dt>{{ store.t('home.errorCodeLabel') }}</dt>
        <dd data-testid="home-cloud-code">{{ code }}</dd>
      </div>
      <div v-else class="homestate__row">
        <dt>{{ store.t('home.errorNoCode') }}</dt>
      </div>
      <div v-if="message" class="homestate__row">
        <dt>{{ store.t('home.errorMessageLabel') }}</dt>
        <dd class="homestate__message" data-testid="home-cloud-message">{{ message }}</dd>
      </div>
    </dl>

    <div class="homestate__actions">
      <button
        v-if="!needsReauth"
        type="button"
        class="btn btn--primary"
        data-testid="home-retry"
        :disabled="busy"
        @click="retry"
      >
        <Icon name="refresh" :size="14" :class="{ spinning: busy }" />
        {{ showError ? store.t('home.retry') : store.t('home.emptyRefresh') }}
      </button>
      <!-- A rejected stored token cannot be fixed by retrying the same token: lead with
           signing out so the QR panel can issue a fresh session. -->
      <button
        type="button"
        :class="needsReauth ? 'btn btn--primary' : 'btn btn--outline'"
        data-testid="home-signout"
        :disabled="busy"
        @click="signOut"
      >
        <Icon name="logout" :size="14" />
        {{ needsReauth ? store.t('home.signInAgain') : store.t('home.signOut') }}
      </button>
      <button
        v-if="needsReauth"
        type="button"
        class="btn btn--outline"
        data-testid="home-retry"
        :disabled="busy"
        @click="retry"
      >
        <Icon name="refresh" :size="14" :class="{ spinning: busy }" />
        {{ store.t('home.retry') }}
      </button>
    </div>

    <p class="homestate__hint" data-testid="home-hint">
      {{ showError ? store.t(guidanceKey) : store.t('home.signOutHint') }}
    </p>
  </section>
</template>
