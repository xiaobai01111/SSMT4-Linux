<script setup lang="ts">
import GamePathInput from '@/components/games/GamePathInput.vue'
import { usePreferencesStore } from '@/stores/preferences'
import { loaderFor, runtimePaths, type MigotoMode } from '@/features/games/launch'
import type { MigotoOptions, MigotoSnapshot, ToolOptions, ToolValue } from '@/features/mods/migoto'
import {
  managedTool, renderSections, toolDefaults, toolFor, toolIssue, toolSections, validToolPath, type ToolField,
} from '@/features/mods/toolPreview'

const props = defineProps<{
  importer: MigotoSnapshot['importers'][number]
  draft: MigotoOptions
  mode: MigotoMode
  disabled: boolean
  invalidPaths: boolean
}>()
const t = useUiText()
const preferences = usePreferencesStore()
const id = useId()
const loader = computed(() => loaderFor(props.mode))
const spec = computed(() => toolFor(props.mode))
const managed = computed(() => spec.value && managedTool(spec.value, props.importer))
const current = computed(() => props.draft.tools?.[props.importer.gameId])
const saved = computed(() => current.value?.[props.mode])
const values = computed<ToolOptions>(() => spec.value ? toolDefaults(spec.value, saved.value) : {})
const invalid = computed(() => !!spec.value?.invalidHint && props.invalidPaths)

// 读默认值不标记为未保存。编辑时逐层替换，不能改动宿主返回的基线或兄弟模式。
function replace(settings?: ToolOptions) {
  const { draft, mode, importer } = props
  const game = { ...current.value }
  if (settings) game[mode] = settings
  else delete game[mode]
  const tools = { ...draft.tools }
  if (Object.keys(game).length) tools[importer.gameId] = game
  else delete tools[importer.gameId]
  if (Object.keys(tools).length) draft.tools = tools
  else delete draft.tools
}

function change(key: string, value?: ToolValue) {
  const next = { ...values.value }
  if (value === undefined) delete next[key]
  else next[key] = value
  replace(Object.keys(next).length ? next : undefined)
}

type SelectField = Extract<ToolField, { type: 'select' }>
function selected(field: SelectField) {
  return field.options.find(item => item.value === values.value[field.key])?.id ?? ''
}

function choose(field: SelectField, event: Event) {
  const choice = (event.target as HTMLSelectElement).value
  // 可选字段的空选项表示移除覆盖。必填字段只能选取资源明确登记的值。
  if (!choice && field.default === undefined) return change(field.key)
  const option = field.options.find(item => item.id === choice)
  if (option) change(field.key, option.value)
}

// 预览基于显式保存的覆盖项。没有覆盖项时，资源可单独声明预览所需的模板值。
const preview = computed(() => renderSections(toolSections(props.mode, saved.value, preferences.values.language)))
const toolName = computed(() => loader.value.tool)
const summary = computed(() => toolName.value + ' · ' + t(!managed.value ? 'migoto.tool.manual'
  : saved.value ? 'migoto.tool.custom' : 'migoto.tool.default'))
defineExpose({ summary, toolName })
</script>

<template>
  <section v-if="spec" class="tool-editor" :aria-labelledby="id">
    <div class="heading">
      <strong :id="id">{{ toolName }}</strong>
      <code dir="ltr">{{ loader.config }}</code>
      <button v-if="managed" type="button" class="btn btn-sm" :disabled="disabled || !saved" @click="replace()">
        {{ t('migoto.tool.restore') }}
      </button>
    </div>
    <p v-if="!managed" class="hint">{{ t(spec.manualHint ?? 'migoto.tool.manual') }}</p>
    <template v-else>
      <p class="hint">{{ t('migoto.tool.scope', { game: importer.gameName ?? importer.gameId, name: toolName }) }}</p>
      <fieldset :disabled="disabled">
        <template v-for="field in spec.fields" :key="field.key">
          <GamePathInput v-if="field.type === 'file' || field.type === 'directory'" :model-value="String(values[field.key] ?? '')"
            :label="t(field.label)" :kind="field.type" :placeholder="t('migoto.tool.optional')"
            :invalid="!validToolPath(values[field.key], field.suffix)" @update:model-value="change(field.key, $event)" />
          <div v-else class="row">
            <label :for="id + '-' + field.key">{{ t(field.label) }}</label>
            <input v-if="field.type === 'toggle'" :id="id + '-' + field.key" type="checkbox" class="toggle toggle-sm"
              :checked="values[field.key] === true" @change="change(field.key, !values[field.key])" />
            <select v-else-if="field.type === 'select'" :id="id + '-' + field.key" class="select select-sm"
              :value="selected(field)" @change="choose(field, $event)">
              <option v-if="field.default === undefined" value="">{{ t('migoto.tool.inherit') }}</option>
              <option v-for="option in field.options" :key="option.id" :value="option.id">{{ t(option.label) }}</option>
            </select>
          </div>
        </template>
        <p v-if="invalid && spec.invalidHint" role="alert" class="text-error">{{ t(spec.invalidHint) }}</p>
        <p v-if="spec.hint" class="hint">{{ t(spec.hint) }}</p>
        <NuxtLink v-if="spec.link && importer.taskId" class="btn btn-sm" :to="{ name: 'mods', query: { game: importer.gameId } }">
          {{ t(spec.link) }}
        </NuxtLink>
      </fieldset>
      <details v-if="!invalid">
        <summary>{{ t('migoto.tool.preview') }}</summary>
        <pre v-if="preview" dir="ltr">{{ preview }}</pre>
        <p v-else class="hint">{{ t('migoto.tool.noOverrides') }}</p>
      </details>
    </template>
  </section>
  <p v-else role="alert">{{ t('game.profile.readFailed') }} Runtime/{{ runtimePaths.toolSettings }} · {{ toolIssue ?? loader.protocol }}</p>
</template>

<style scoped>
/* 窄弹窗中标签与控件可换行，长路径只在预览内折行。 */
.tool-editor, fieldset { display: grid; grid-template-columns: minmax(0, 1fr); gap: 0.875rem; min-width: 0; }
.heading, .row { display: flex; align-items: center; gap: 0.625rem; flex-wrap: wrap; }
.heading strong { font-size: 1rem; }
.heading button, .row > :last-child { margin-inline-start: auto; }
.row select { width: min(13rem, 100%); }
fieldset > a { justify-self: start; }
fieldset { padding: 0; border: 0; margin: 0; }
.hint, code { color: var(--appearance-muted); font-size: 0.8125rem; line-height: 1.5; }
details { border-top: 1px solid var(--appearance-border); padding-top: 0.75rem; }
summary { cursor: pointer; }
pre { white-space: pre-wrap; overflow-wrap: anywhere; font-size: 0.8125rem; margin: 0.75rem 0 0; }
</style>
