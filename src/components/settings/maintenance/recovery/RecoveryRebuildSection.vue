<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/checkbox.css'
import 'daisyui/components/table.css'
import type { MetadataStatus } from '@/desktop/bridge'

type RebuildItem = NonNullable<MetadataStatus['rebuild']>['items'][number]

defineProps<{
  report: MetadataStatus
  rebuildGroups: {
    games: Map<string | undefined, { item: RebuildItem, number: number }[]>
    byId: Map<string, RebuildItem>
  }
  rebuildSelected: Set<string>
  profileSelected: Set<string>
  canSelectRebuild: boolean
  canRebuild: boolean
  canSelectProfile: boolean
  canRebuildBrowserProfile: boolean
  label: (group: string, value: string) => string
  reasonText: (reason: string) => string
  rebuildReceiptKind: (kind: string) => string
}>()

const emit = defineEmits<{
  toggleRebuild: [id: string | undefined, event: Event]
  toggleProfile: [id: string | undefined, event: Event]
  openConfirm: [mode: 'rebuild' | 'rebuildBrowserProfile']
}>()

const t = useUiText()
const rebuildTones = {
  trusted: 'badge-success',
  original: 'badge-warning',
  unavailable: 'badge-error',
  archive: 'badge-ghost',
} as const
</script>

<template>
  <!-- 仅存在真实数据库或浏览器档案重建预览时渲染，正常态不留空白占位卡。 -->
  <section v-if="report.rebuild || report.browserProfileRebuild" class="recovery-workspace" aria-labelledby="recovery-workspace-heading">
    <header class="workspace-head">
      <h3 id="recovery-workspace-heading" class="workspace-title">{{ t('dataRecovery.center.recovery.title') }}</h3>
      <p class="workspace-note">{{ t('dataRecovery.center.recovery.subtitle') }}</p>
    </header>

    <section v-if="report.browserProfileRebuild" id="metadata-profile-preview" class="rebuild-block"
      aria-labelledby="metadata-profile-heading">
      <header class="rebuild-head">
        <div class="rebuild-head__text">
          <h4 id="metadata-profile-heading" class="rebuild-title">{{ t('dataRecovery.browserProfile.title') }}</h4>
          <p class="workspace-note">{{ t('dataRecovery.browserProfile.description') }}</p>
        </div>
        <button id="metadata-profile-rebuild" type="button" class="btn btn-sm btn-primary" aria-haspopup="dialog"
          :disabled="!canRebuildBrowserProfile" @click="emit('openConfirm', 'rebuildBrowserProfile')">
          {{ t('dataRecovery.browserProfile.review') }}
        </button>
      </header>

      <p v-if="report.browserProfileRebuild.blocker !== null" class="alert alert-soft alert-warning rebuild-alert" role="alert">
        {{ t('dataRecovery.browserProfile.blocked') }} <bdi>{{ reasonText(report.browserProfileRebuild.blocker) }}</bdi>
      </p>

      <div v-if="report.browserProfileRebuild.items.length" class="table-panel">
        <div class="table-scroll">
          <table class="table table-sm recovery-table">
            <thead>
              <tr>
                <th scope="col">{{ t('dataRecovery.browserProfile.category') }}</th>
                <th scope="col">{{ t('dataRecovery.browserProfile.origin') }}</th>
                <th scope="col">{{ t('dataRecovery.details') }}</th>
                <th scope="col">{{ t('dataRecovery.rebuild.select') }}</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="(item, index) in report.browserProfileRebuild.items" :key="item.id ?? index"
                :data-kind="item.kind" :data-origin="item.origin" :data-number="index + 1"
                :class="{ 'row--selected': item.id && profileSelected.has(item.id) }">
                <th scope="row" class="item-kind">
                  {{ t('dataRecovery.rebuildReceipt.item', { n: index + 1, kind: label('kind', item.kind) }) }}
                </th>
                <td>
                  <code v-if="item.origin" class="item-key"><bdi>{{ item.origin }}</bdi></code>
                  <span v-else>{{ t('dataRecovery.browserProfile.unknownOrigin') }}</span>
                </td>
                <td class="details-cell">
                  <bdi v-if="item.reason" :id="`metadata-profile-reason-${index}`">{{ reasonText(item.reason) }}</bdi>
                </td>
                <td>
                  <input type="checkbox" class="checkbox checkbox-sm" :value="item.id"
                    :checked="!!item.id && profileSelected.has(item.id)" :disabled="!item.id || !canSelectProfile"
                    :aria-label="t('dataRecovery.rebuild.selectItem', { kind: label('kind', item.kind), key: item.origin ?? t('dataRecovery.browserProfile.unknownOrigin') })"
                    :aria-describedby="item.reason ? `metadata-profile-reason-${index}` : undefined"
                    @change="emit('toggleProfile', item.id, $event)">
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>
      <p v-else class="workspace-note">{{ t('dataRecovery.browserProfile.empty') }}</p>
    </section>

    <section v-if="report.rebuild" id="metadata-rebuild-preview" class="rebuild-block"
      aria-labelledby="metadata-rebuild-heading">
      <header class="rebuild-head">
        <div class="rebuild-head__text">
          <h4 id="metadata-rebuild-heading" class="rebuild-title">{{ t('dataRecovery.rebuild.title') }}</h4>
          <p class="workspace-note">{{ t('dataRecovery.rebuild.description') }}</p>
        </div>
        <button id="metadata-rebuild" type="button" class="btn btn-sm btn-primary" aria-haspopup="dialog"
          :disabled="!canRebuild" @click="emit('openConfirm', 'rebuild')">
          {{ t('dataRecovery.rebuild.review') }}
        </button>
      </header>

      <p v-if="report.rebuild.schemaOnly" class="workspace-note">{{ t('dataRecovery.rebuild.schemaOnly') }}</p>
      <p v-if="report.rebuild.blocker !== null" class="alert alert-soft alert-warning rebuild-alert" role="alert">
        {{ t('dataRecovery.rebuild.blocked') }} <bdi>{{ reasonText(report.rebuild.blocker) }}</bdi>
      </p>

      <div v-if="report.rebuild.items.length" class="table-panel">
        <div class="table-scroll">
          <table class="table table-sm recovery-table">
            <thead>
              <tr>
                <th scope="col">{{ t('dataRecovery.item') }}</th>
                <th scope="col">{{ t('dataRecovery.stateLabel') }}</th>
                <th scope="col">{{ t('dataRecovery.details') }}</th>
                <th scope="col">{{ t('dataRecovery.rebuild.select') }}</th>
              </tr>
            </thead>
            <tbody v-for="[game, items] in rebuildGroups.games" :key="game ?? ''">
              <tr class="rowgroup-row">
                <th scope="rowgroup" colspan="4">
                  {{ t(game ? 'dataRecovery.rebuild.game' : 'dataRecovery.rebuild.shared') }}
                  <bdi v-if="game">{{ game }}</bdi>
                </th>
              </tr>
              <tr v-for="{ item, number } in items" :key="item.id ?? `${item.kind}:${item.key}`"
                :data-rebuild-status="item.status" :data-kind="item.kind" :data-key="item.key" :data-number="number"
                :class="{ 'row--selected': item.id && rebuildSelected.has(item.id) }">
                <th scope="row" class="item-cell">
                  <span class="item-identity">
                    <span class="item-kind">{{ t('dataRecovery.rebuildReceipt.item', {
                      n: number,
                      kind: item.kind === 'database' ? rebuildReceiptKind(item.key === '*' ? 'database-other' : 'database-schema') : label('kind', item.kind),
                    }) }}</span>
                    <code v-if="item.kind !== 'database'" class="item-key"><bdi>{{ item.key }}</bdi></code>
                  </span>
                </th>
                <td class="state-cell">
                  <span class="badge badge-sm badge-soft" :class="rebuildTones[item.status]">
                    {{ t(`dataRecovery.rebuild.status.${item.status}`) }}
                  </span>
                </td>
                <td class="details-cell">
                  <div class="detail-stack">
                    <p v-if="item.needsConfiguration.length" class="detail-line detail-line--warn">
                      {{ t('dataRecovery.needsConfiguration') }} <bdi>{{ item.needsConfiguration.join(' · ') }}</bdi>
                    </p>
                    <p v-if="item.runtimeRefs?.length" class="detail-line">
                      {{ t('dataRecovery.rebuild.runtimeRefs') }} <bdi>{{ item.runtimeRefs.join(' · ') }}</bdi>
                    </p>
                    <p v-if="item.requires" class="detail-line detail-line--warn">
                      {{ t('dataRecovery.rebuild.requiresInstall') }} <bdi>{{ rebuildGroups.byId.get(item.requires)?.key }}</bdi>
                    </p>
                    <p v-if="item.reason" class="detail-line"><bdi>{{ reasonText(item.reason) }}</bdi></p>
                  </div>
                </td>
                <td>
                  <input type="checkbox" class="checkbox checkbox-sm" :value="item.id"
                    :checked="!!item.id && rebuildSelected.has(item.id)" :disabled="!item.id || !canSelectRebuild"
                    :aria-label="t('dataRecovery.rebuild.selectItem', { kind: label('kind', item.kind), key: item.key })"
                    @change="emit('toggleRebuild', item.id, $event)">
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>
    </section>
  </section>
</template>

<style scoped>
.recovery-workspace {
  min-inline-size: 0;
  overflow: hidden;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box);
  background: var(--appearance-card);
}

.workspace-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.375rem 1rem;
  padding: 0.75rem var(--group-inset);
  background: color-mix(in srgb, var(--color-base-200) 50%, var(--appearance-card));
}

.workspace-title {
  margin: 0;
  font-size: 0.9375rem;
  font-weight: 650;
}

.workspace-note {
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  line-height: 1.45;
}

.rebuild-block {
  display: grid;
  gap: 0.625rem;
  min-inline-size: 0;
  padding: 0.875rem var(--group-inset);
  border-block-start: 1px solid var(--appearance-border);
}

.rebuild-head {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-start;
  justify-content: space-between;
  gap: 0.5rem 0.75rem;
}

.rebuild-head__text {
  display: grid;
  gap: 0.1875rem;
  flex: 1 1 16rem;
  min-inline-size: 0;
}

.rebuild-title {
  margin: 0;
  font-size: 0.875rem;
  font-weight: 650;
}

.rebuild-alert { font-size: 0.8125rem; }

.table-panel {
  min-inline-size: 0;
  overflow: hidden;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-100);
}

.table-scroll { min-inline-size: 0; max-inline-size: 100%; overflow-x: auto; scrollbar-width: thin; }
.recovery-table { inline-size: 100%; }

.recovery-table :where(th, td) {
  padding: 0.5625rem 0.75rem;
  vertical-align: top;
  text-align: start;
}

.recovery-table thead tr,
.rowgroup-row {
  background: color-mix(in srgb, var(--color-base-200) 60%, var(--color-base-100));
}

.recovery-table thead th,
.rowgroup-row th {
  color: var(--appearance-muted);
  font-size: 0.75rem;
  font-weight: 600;
}

.recovery-table tbody tr { border-block-start: 1px solid var(--appearance-border); }
.recovery-table tbody tr.row--selected { background: color-mix(in srgb, var(--appearance-accent) 6%, transparent); }
.item-cell { min-inline-size: 11rem; }
.item-identity { display: grid; justify-items: start; gap: 0.25rem; }
.item-kind { font-size: 0.8125rem; font-weight: 600; }

.item-key {
  padding: 0.0625rem 0.375rem;
  border-radius: 0.25rem;
  background: var(--color-base-200);
  font: 0.75rem/1.35 ui-monospace, monospace;
  overflow-wrap: anywhere;
}

.state-cell { white-space: nowrap; }
.details-cell { min-inline-size: 12rem; max-inline-size: 28rem; overflow-wrap: anywhere; }
.detail-stack { display: grid; gap: 0.25rem; font-size: 0.8125rem; line-height: 1.4; }
.detail-line { color: var(--text); }
.detail-line--warn { color: var(--color-warning); }
.badge { white-space: nowrap; }
</style>
