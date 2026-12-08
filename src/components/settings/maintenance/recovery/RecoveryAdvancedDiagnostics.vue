<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/collapse.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import type { MetadataStatus } from '@/desktop/bridge'
import type { MetadataBridge } from '@/desktop/metadata'
import DiagnosticReport from '../DiagnosticReport.vue'

defineProps<{
  bridge: Pick<MetadataBridge, 'previewDiagnosticReport' | 'saveDiagnosticReport'>
  report?: MetadataStatus
  pendingBrowserSources: string[]
  temporaryProfile: boolean
  databaseUnavailable: boolean
  formatDate: (time: number | null | undefined) => string
}>()

const t = useUiText()
</script>

<template>
  <section class="advanced-panel" aria-labelledby="recovery-advanced-heading">
    <h3 id="recovery-advanced-heading" class="sr-only">{{ t('dataRecovery.center.advanced.title') }}</h3>

    <DiagnosticReport :bridge="bridge" />

    <!-- 固定恢复目录、启停校验记录与报告标识默认折叠，不占据主界面视野。 -->
    <details v-if="report" class="collapse tech-details">
      <summary class="collapse-title tech-summary">
        <AppIcon name="chevron" class="tech-chevron" />
        <span>{{ t('dataRecovery.center.advanced.technicalToggle') }}</span>
      </summary>
      <div class="collapse-content tech-content">
        <dl class="tech-grid">
          <div class="tech-row tech-row--wide">
            <dt>
              <AppIcon name="folder" />
              <span>{{ t('dataRecovery.directory') }}</span>
            </dt>
            <dd><code><bdi>{{ report.directory }}</bdi></code></dd>
          </div>

          <div class="tech-row">
            <dt>{{ t('dataRecovery.started') }}</dt>
            <dd class="tabular-nums">{{ formatDate(report.startedAt == null ? null : report.startedAt * 1000) }}</dd>
          </div>

          <div class="tech-row">
            <dt>{{ t('dataRecovery.closed') }}</dt>
            <dd class="tabular-nums">{{ formatDate(report.closedAt == null ? null : report.closedAt * 1000) }}</dd>
          </div>

          <div class="tech-row">
            <dt>{{ t('dataRecovery.center.advanced.reportId') }}</dt>
            <dd><code><bdi>{{ report.reportId || t('dataRecovery.notRecorded') }}</bdi></code></dd>
          </div>

          <div v-if="pendingBrowserSources.length" class="tech-row tech-row--wide">
            <dt>{{ t('dataRecovery.center.advanced.browserSourceIds') }}</dt>
            <dd><ul><li v-for="key in pendingBrowserSources" :key="key"><code><bdi>{{ key }}</bdi></code></li></ul></dd>
          </div>

          <div class="tech-row">
            <dt>{{ t('dataRecovery.center.advanced.runtimeFlags') }}</dt>
            <dd class="tech-badges">
              <span class="badge badge-xs badge-ghost">
                {{ t(temporaryProfile ? 'dataRecovery.center.advanced.profileTemporary' : 'dataRecovery.center.advanced.profileStandard') }}
              </span>
              <span class="badge badge-xs badge-ghost">
                {{ t(databaseUnavailable ? 'dataRecovery.center.advanced.dbUnavailable' : 'dataRecovery.center.advanced.dbReady') }}
              </span>
            </dd>
          </div>
        </dl>
      </div>
    </details>
  </section>
</template>

<style scoped>
.advanced-panel {
  display: grid;
}

.tech-details {
  border: 0;
  border-radius: 0;
  border-block-start: 1px solid var(--appearance-border);
  background: color-mix(in srgb, var(--color-base-200) 40%, var(--appearance-card));
}

.tech-summary {
  display: flex;
  align-items: center;
  gap: 0.4375rem;
  min-block-size: 0;
  padding: 0.5625rem var(--group-inset);
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  font-weight: 500;
  cursor: pointer;
}

.tech-summary:hover {
  background: var(--hover);
  color: var(--text);
}

.tech-chevron {
  transition: transform 0.15s;
}

details:not([open]) .tech-chevron {
  transform: rotate(-90deg);
}

.tech-content {
  padding: 0;
}

details[open] .tech-content {
  border-block-start: 1px solid var(--appearance-border);
  background: var(--color-base-100);
}

.tech-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 0.625rem 1.25rem;
  margin: 0;
  padding: 0.75rem var(--group-inset);
  font-size: 0.8125rem;
}

.tech-row {
  display: grid;
  gap: 0.1875rem;
  min-inline-size: 0;
}

.tech-row--wide {
  grid-column: 1 / -1;
}

.tech-row dt {
  display: inline-flex;
  align-items: center;
  gap: 0.375rem;
  color: var(--appearance-muted);
  font-size: 0.75rem;
}

.tech-row dd {
  margin: 0;
  color: var(--text);
  overflow-wrap: anywhere;
}

.tech-row code {
  font: 0.75rem/1.4 ui-monospace, monospace;
}

.tech-badges {
  display: flex;
  flex-wrap: wrap;
  gap: 0.375rem;
}

.tabular-nums { font-variant-numeric: tabular-nums; }

.sr-only {
  position: absolute;
  inline-size: 1px;
  block-size: 1px;
  margin: 0;
  overflow: hidden;
  clip-path: inset(50%);
  white-space: nowrap;
}

@container (max-width: 36rem) {
  .tech-grid {
    grid-template-columns: minmax(0, 1fr);
  }
}

@media (prefers-reduced-motion: reduce) {
  .tech-chevron {
    transition: none;
  }
}
</style>
