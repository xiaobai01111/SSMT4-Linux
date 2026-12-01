<script setup lang="ts">
import AppearanceGroup from '@/components/settings/shared/AppearanceGroup.vue'
import AppIcon from '@/components/icons/AppIcon.vue'
import { useStorageStore } from '@/stores/storage/locations'

const storage = useStorageStore()
const t = useUiText()
onMounted(() => void storage.run('read'))
const rows = [
  { key: 'data', label: 'settings.storage.dataDirectory', reset: 'settings.storage.useDefault' },
  { key: 'config', label: 'settings.storage.configDirectory', reset: 'settings.storage.followData' },
] as const

const title = () => t('storage.title')
useFeedbackNotice(() => {
  if (!storage.available) return { type: 'info', title: title(), text: t('settings.storage.desktopOnly'), persistent: true }
  if (storage.readError) return {
    type: 'error', title: title(), text: storage.readError, persistent: true,
    action: !storage.snapshot || storage.readFailure
      ? { label: t('settings.storage.reload'), run: () => storage.run('read'), disabled: () => storage.busy } : undefined,
  }
})
useFeedbackNotice(() => storage.snapshot?.pending ? {
  type: 'warning', title: title(), persistent: true,
  text: t('settings.storage.restartWarning'),
} : undefined)
</script>

<template>
  <AppearanceGroup :title="title()">
    <template v-if="storage.available">
      <p class="storage-note">{{ t('settings.storage.destinationHelp') }}</p>
      <div v-for="row in rows" :key="row.key" class="storage-row">
        <div class="storage-location">
          <span :id="'label-' + row.key" class="storage-label">{{ t(row.label) }}</span>
          <span :id="'path-' + row.key" class="storage-path" dir="auto">
            <template v-if="storage.snapshot?.active[row.key]">{{ storage.snapshot.active[row.key] }}</template>
            <template v-else>{{ storage.readFailure && !storage.busy ? '—' : t('settings.storage.loading') }}</template>
          </span>
          <div v-if="storage.snapshot && storage.snapshot.active[row.key] !== storage.snapshot.next[row.key]" class="storage-next" dir="auto">
            {{ t('settings.storage.migrationDestination', { path: storage.snapshot.next[row.key] }) }}
          </div>
        </div>
        <div class="storage-actions">
          <button
            v-if="storage.snapshot?.overrides[row.key]" :id="'reset-' + row.key" class="storage-reset"
            type="button" :disabled="storage.busy" :aria-labelledby="'reset-' + row.key + ' label-' + row.key"
            @click="storage.run('reset', row.key)"
          >{{ t(row.reset) }}</button>
          <button
            :id="'choose-' + row.key" type="button" :disabled="storage.busy || !storage.snapshot"
            :aria-labelledby="'choose-' + row.key + ' label-' + row.key" @click="storage.run('choose', row.key)"
          ><AppIcon name="folder" />{{ t('settings.storage.changeLocation') }}</button>
        </div>
      </div>
      <div v-if="storage.snapshot?.pending" class="storage-pending">
        <div class="storage-actions">
          <button id="cancel-storage" type="button" :disabled="storage.busy" @click="storage.run('cancel')">{{ t('settings.storage.cancelMigration') }}</button>
          <button id="restart-storage" class="storage-primary" type="button" :disabled="storage.busy" @click="storage.run('restart')">{{ t('settings.storage.restartAndMigrate') }}</button>
        </div>
      </div>
    </template>
  </AppearanceGroup>
</template>

<style scoped>
.storage-note, .storage-path, .storage-next {
  margin: 0;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.5;
}
.storage-note { padding-block: 0.625rem 0.25rem; }
.storage-row, .storage-pending {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.625rem 1rem;
  padding-block: 0.75rem;
}
.storage-row + .storage-row, .storage-pending { border-block-start: 1px solid var(--appearance-border); }
.storage-pending { justify-content: end; }
.storage-location { display: grid; gap: 0.125rem; flex: 1 1 15rem; min-inline-size: 0; overflow-wrap: anywhere; }
.storage-label { font-size: 0.9375rem; font-weight: 550; }
.storage-path { font-family: ui-monospace, monospace; }
.storage-next { color: var(--appearance-accent); }
.storage-actions { display: flex; flex-wrap: wrap; gap: 0.375rem; align-items: center; }
button {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 0.375rem;
  padding: 0.3125rem 0.75rem;
  border: 1px solid var(--appearance-border);
  border-radius: 0.375rem;
  background: var(--canvas);
  font-size: 0.8125rem;
}
button:hover:enabled { background: var(--hover); }
button:disabled { opacity: 0.55; }
button svg { inline-size: 1rem; block-size: 1rem; }
.storage-reset { border-color: transparent; background: transparent; color: var(--appearance-muted); }
.storage-primary { background: var(--appearance-accent); color: light-dark(white, #111a23); font-weight: 600; }
.storage-primary:hover:enabled { background: var(--appearance-accent); filter: brightness(1.1); }
</style>
