<script setup lang="ts">
/**
 * About: version, upstream evaluated SHA, engine SHA + patch hash from the typed
 * `about_info` command (never hardcoded), feature-matrix counts and the player policy.
 * The fork statement is explicit; nothing here claims upstream parity or official status.
 */
import { computed } from "vue";

import Icon from "../components/Icon.vue";
import { useAppStore } from "../stores/context";
import { deferred16GridEnabled } from "../config/features";

const store = useAppStore();
const about = computed(() => store.state.about);
const isMock = computed(() => about.value?.dataSource === "mock");
const grid16Label = computed(() =>
  store.t(deferred16GridEnabled() ? "about.grid16" : "about.grid16Disabled"),
);
</script>

<template>
  <section class="page about" data-testid="about-view">
    <header class="page__head about__hero">
      <div class="about__brand">
        <span class="brand-mark brand-mark--large" aria-hidden="true">
          <Icon name="camera" :size="22" />
        </span>
        <div>
          <h2>{{ about?.appName ?? store.t('app.name') }}</h2>
          <p class="page__sub">{{ store.t('about.subtitle') }}</p>
        </div>
      </div>
      <div class="about__chips">
        <span class="chip" data-testid="about-version">
          {{ store.t('about.version') }} {{ about?.appVersion ?? '—' }}
        </span>
        <span class="chip">{{ store.t('about.channel') }}: {{ about?.appChannel ?? '—' }}</span>
        <span v-if="isMock" class="chip chip--warn" data-testid="about-mock-badge">
          <Icon name="eye" :size="12" /> {{ store.t('app.mockBadge') }}
        </span>
        <span class="chip chip--warn">{{ store.t('app.underConstruction') }}</span>
      </div>
    </header>

    <p class="fork-notice" data-testid="about-fork-notice">
      <Icon name="info" :size="16" />
      <span>{{ store.t('about.forkNotice') }}</span>
    </p>
    <p class="fork-notice fork-notice--quiet">
      <Icon name="shield" :size="16" />
      <span data-testid="about-fork-notice-2">{{ store.t(isMock ? 'about.forkNotice2.mock' : 'about.forkNotice2') }}</span>
    </p>

    <div v-if="about" class="cards">
      <section class="card">
        <h3><Icon name="globe" :size="15" /> {{ store.t('about.upstream') }}</h3>
        <dl class="kv">
          <dt>{{ store.t('about.repo') }}</dt>
          <dd>{{ about.upstream.repository }}</dd>
          <dt>{{ store.t('about.tag') }}</dt>
          <dd>{{ about.upstream.tag }}</dd>
          <dt>{{ store.t('about.commit') }}</dt>
          <dd>
            <code :title="about.upstream.commit" data-testid="about-upstream-commit">{{ about.upstream.commit }}</code>
          </dd>
          <dt>{{ store.t('about.recordedAt') }}</dt>
          <dd>{{ about.upstream.recordedAt }}</dd>
        </dl>
      </section>

      <section class="card">
        <h3><Icon name="engine" :size="15" /> {{ store.t('about.engine') }}</h3>
        <dl class="kv">
          <dt>{{ store.t('about.repo') }}</dt>
          <dd>{{ about.engine.repository }}</dd>
          <dt>{{ store.t('about.commit') }}</dt>
          <dd>
            <code :title="about.engine.baseCommit" data-testid="about-engine-commit">{{ about.engine.baseCommit }}</code>
          </dd>
          <dt>{{ store.t('about.patch') }}</dt>
          <dd>
            <code data-testid="about-patch-sha">{{ about.engine.patchSha256 }}</code>
          </dd>
          <dt>SHA-256</dt>
          <dd class="kv__flags">
            <span
              class="flag"
              :class="about.engine.patchHashMatchesLock ? 'flag--ok' : 'flag--error'"
              data-testid="about-patch-match"
            >
              <Icon :name="about.engine.patchHashMatchesLock ? 'check' : 'warning'" :size="12" />
              {{ about.engine.patchHashMatchesLock ? store.t('about.patchMatch') : store.t('about.patchMismatch') }}
            </span>
            <span
              class="flag"
              :class="about.engine.baseCommitMatchesLock ? 'flag--ok' : 'flag--error'"
              data-testid="about-base-commit-match"
            >
              <Icon :name="about.engine.baseCommitMatchesLock ? 'check' : 'warning'" :size="12" />
              {{ about.engine.baseCommitMatchesLock ? store.t('about.baseCommitMatch') : store.t('about.baseCommitMismatch') }}
            </span>
          </dd>
          <dt>License</dt>
          <dd>{{ about.engine.license }}</dd>
        </dl>
      </section>

      <section class="card">
        <h3><Icon name="grid" :size="15" /> {{ store.t('about.featureMatrix') }}</h3>
        <p class="card__hint" data-testid="about-feature-total">
          {{ store.t('about.featureTotal', { count: about.features.total }) }}
        </p>
        <div class="stat-grid">
          <div class="stat">
            <span class="stat__value">{{ about.features.implemented }}</span>
            <span class="stat__label">{{ store.t('about.featureImplemented') }}</span>
          </div>
          <div class="stat">
            <span class="stat__value">{{ about.features.absent }}</span>
            <span class="stat__label">{{ store.t('about.featureAbsent') }}</span>
          </div>
          <div class="stat">
            <span class="stat__value">{{ about.features.required }}</span>
            <span class="stat__label">{{ store.t('about.featureRequired') }}</span>
          </div>
          <div class="stat">
            <span class="stat__value">{{ about.features.deferred }}</span>
            <span class="stat__label">{{ store.t('about.featureDeferred') }}</span>
          </div>
          <div class="stat">
            <span class="stat__value">{{ about.features.notApplicable }}</span>
            <span class="stat__label">{{ store.t('about.featureNotApplicable') }}</span>
          </div>
          <div class="stat stat--fork">
            <span class="stat__value">16</span>
            <span class="stat__label">{{ grid16Label }}</span>
          </div>
        </div>
      </section>

      <section class="card">
        <h3><Icon name="monitor" :size="15" /> {{ store.t('about.playerPolicy') }}</h3>
        <dl class="kv">
          <dt>{{ store.t('about.primary') }}</dt>
          <dd>{{ about.player.primary }}</dd>
          <dt>{{ store.t('about.fallback') }}</dt>
          <dd>{{ about.player.fallback }}</dd>
          <dt>{{ store.t('about.audio') }}</dt>
          <dd>{{ about.player.audio }}</dd>
          <dt>{{ store.t('about.nativeBackend') }}</dt>
          <dd>{{ store.t('about.nativeBackendNone') }}</dd>
          <dt>{{ store.t('about.adr') }}</dt>
          <dd><code>{{ about.player.adr }}</code></dd>
          <dt>{{ store.t('about.integratedBy') }}</dt>
          <dd>{{ about.player.integratedBy }}</dd>
        </dl>
      </section>

      <section class="card">
        <h3><Icon name="key" :size="15" /> {{ store.t('about.origin') }}</h3>
        <dl class="kv">
          <dt>Origin</dt>
          <dd><code data-testid="about-origin">{{ store.state.origin?.origin ?? '—' }}</code></dd>
          <dt>{{ store.t('about.allocation') }}</dt>
          <dd>
            {{
              store.state.origin?.allocation === 'fixed_env'
                ? store.t('about.allocationFixed')
                : store.t('about.allocationEphemeral')
            }}
          </dd>
          <dt>{{ store.t('about.dataSource') }}</dt>
          <dd>{{ about.dataSource === 'mock' ? store.t('source.mock') : store.t('source.live') }}</dd>
        </dl>
        <p class="card__hint">{{ store.t('about.originHint') }}</p>
      </section>
    </div>

    <div v-else class="skeleton-block" data-testid="about-skeleton" />
  </section>
</template>
