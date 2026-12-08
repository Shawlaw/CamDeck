<script setup lang="ts">
/** Failure/info banners: engine down, device list error, expired account session. */
import Icon from "./Icon.vue";
import { useAppStore } from "../stores/context";
import type { BannerState } from "../stores/app";

defineProps<{ banners: BannerState[] }>();
const emit = defineEmits<{
  action: [action: NonNullable<BannerState["action"]>["action"]];
  /** C16d R1: the dismissed banner's id, so dismissing one does not dismiss the others. */
  dismiss: [id: string];
}>();
const store = useAppStore();
</script>

<template>
  <div
    v-if="banners.length"
    class="banner-stack"
    aria-live="polite"
    :aria-label="store.t('a11y.banner')"
  >
    <section
      v-for="banner in banners"
      :key="banner.id"
      class="banner"
      :class="`banner--${banner.kind}`"
      :data-testid="`banner-${banner.id}`"
      role="status"
    >
      <Icon :name="banner.kind === 'info' ? 'info' : 'warning'" :size="18" />
      <div class="banner__body">
        <strong class="banner__title">{{ banner.title }}</strong>
        <p class="banner__message">{{ banner.message }}</p>
      </div>
      <div class="banner__actions">
        <button
          v-if="banner.action"
          type="button"
          class="btn btn--small btn--outline"
          :data-testid="`banner-action-${banner.action.action}`"
          @click="emit('action', banner.action.action)"
        >
          {{ banner.action.label }}
        </button>
        <button
          v-if="banner.dismissible"
          type="button"
          class="btn btn--icon btn--ghost"
          data-testid="banner-dismiss"
          :aria-label="store.t('action.dismiss')"
          @click="emit('dismiss', banner.id)"
        >
          <Icon name="close" :size="14" />
        </button>
      </div>
    </section>
  </div>
</template>
