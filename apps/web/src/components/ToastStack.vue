<script setup lang="ts">
/** Transient notifications with explicit dismiss (never the only signal for failures). */
import Icon from "./Icon.vue";
import { useAppStore } from "../stores/context";
import type { ToastState } from "../stores/app";

defineProps<{ toasts: ToastState[] }>();
const emit = defineEmits<{ dismiss: [id: number] }>();
const store = useAppStore();
</script>

<template>
  <div
    v-if="toasts.length"
    class="toast-stack"
    role="status"
    aria-live="polite"
    :aria-label="store.t('a11y.toast')"
  >
    <div
      v-for="toast in toasts"
      :key="toast.id"
      class="toast"
      :class="`toast--${toast.kind}`"
      :data-testid="`toast-${toast.id}`"
    >
      <Icon
        :name="toast.kind === 'error' ? 'warning' : toast.kind === 'success' ? 'check' : 'info'"
        :size="15"
      />
      <span class="toast__message">{{ toast.message }}</span>
      <button
        type="button"
        class="btn btn--icon btn--ghost toast__close"
        :data-testid="`toast-dismiss-${toast.id}`"
        :aria-label="store.t('action.dismiss')"
        @click="emit('dismiss', toast.id)"
      >
        <Icon name="close" :size="13" />
      </button>
    </div>
  </div>
</template>
