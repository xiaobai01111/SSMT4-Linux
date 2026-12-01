<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/button.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import { handledFailure } from '@/diagnostics/operations'
import { useStorageStore } from '@/stores/storage/locations'

const storage = useStorageStore()
const t = useUiText()
const desktop = import.meta.client ? window.ssmt4Desktop : undefined
const resourcePath = defineModel<string | undefined>({ required: true })
const resourceError = ref('')
const busy = defineModel<boolean>('busy', { required: true })

async function readResource() {
  if (!desktop?.resourceCheck || busy.value) return
  busy.value = true
  resourceError.value = ''
  try {
    const reply = await desktop.resourceCheck('read')
    if (!reply || reply.error) throw reply
    resourcePath.value = reply.directory || undefined
    if (!resourcePath.value) resourceError.value = 'onboarding.storage.resourceUnavailable'
  } catch (cause) {
    resourcePath.value = undefined
    resourceError.value = handledFailure('resources_check', cause, 'onboarding.storage.resourceUnavailable')
  } finally {
    busy.value = false
  }
}

function refresh() {
  if (desktop?.storage) void storage.run('read')
  void readResource()
}
onMounted(refresh)
</script>

<template>
  <div class="document-step setup-form">
    <header>
      <h1 id="storage-heading">{{ t('onboarding.steps.storage') }}</h1>
      <p>{{ t('onboarding.storage.intro') }}</p>
    </header>
    <p v-if="!desktop?.storage" class="setup-message">{{ t('settings.storage.desktopOnly') }}</p>
    <p v-else-if="storage.busy && !storage.snapshot" class="setup-message" role="status">{{ t('settings.storage.loading') }}</p>
    <section v-if="storage.readError || resourceError" class="alert document-note" role="status">
      <AppIcon name="shield" />
      <div>
        <p v-if="storage.readError">{{ storage.readError }}</p>
        <p v-if="resourceError">{{ t(resourceError) }}</p>
        <button type="button" class="btn btn-sm" :disabled="storage.busy || busy" @click="refresh">{{ t('settings.retry') }}</button>
      </div>
    </section>
    <div class="setup-fields">
      <section class="setup-field" aria-labelledby="setup-data">
        <div>
          <h2 id="setup-data">{{ t('settings.storage.dataDirectory') }}</h2>
          <p>{{ t('onboarding.storage.dataHelp') }}</p>
          <code><bdi>{{ storage.snapshot?.active.data ?? '—' }}</bdi></code>
        </div>
        <div v-if="desktop?.storage" class="setup-actions">
          <button v-if="storage.snapshot?.overrides.data" type="button" class="btn btn-sm" :disabled="storage.busy"
            aria-describedby="setup-data" @click="storage.run('reset', 'data')">{{ t('settings.storage.useDefault') }}</button>
          <button type="button" class="btn btn-sm" :disabled="storage.busy || !storage.snapshot"
            aria-describedby="setup-data" @click="storage.run('choose', 'data')">{{ t('settings.storage.changeLocation') }}</button>
        </div>
      </section>
      <section class="setup-field" aria-labelledby="setup-resource">
        <div>
          <h2 id="setup-resource">{{ t('onboarding.storage.resources') }}</h2>
          <p>{{ t('onboarding.storage.resourceHelp') }}</p>
          <code><bdi>{{ resourcePath ?? '—' }}</bdi></code>
        </div>
      </section>
      <section class="setup-field" aria-labelledby="setup-games">
        <div>
          <h2 id="setup-games">{{ t('onboarding.storage.games') }}</h2>
          <p>{{ t('onboarding.storage.gamesHelp') }}</p>
          <code><bdi>{{ storage.snapshot ? `${storage.snapshot.active.data.replace(/\/$/, '')}/Game` : '—' }}</bdi></code>
        </div>
      </section>
    </div>
    <!-- 目录切换走已存在的迁移事务。一直展示仍在使用的目录，不预先写目标。 -->
    <aside v-if="storage.snapshot?.pending" class="alert document-note" aria-labelledby="storage-pending">
      <AppIcon name="folder" />
      <div>
        <strong id="storage-pending">{{ t('onboarding.storage.pending') }}</strong>
        <p>{{ t('onboarding.storage.restartHelp') }}</p>
        <code><bdi>{{ storage.snapshot.next.data }}</bdi></code>
        <div><button type="button" class="btn btn-sm" :disabled="storage.busy" @click="storage.run('cancel')">{{ t('settings.storage.cancelMigration') }}</button></div>
      </div>
    </aside>
  </div>
</template>

<style scoped src="./document-step.css"></style>
<style scoped src="./setup-form.css"></style>
<style scoped>
/* 路径过长时，两个目录按钮可以在窄屏上一起移到下一行。 */
.setup-actions { display: flex; flex-wrap: wrap; gap: 0.375rem; }
</style>
