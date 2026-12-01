<script setup lang="ts">
import SettingsForm from '@/components/settings/shared/SettingsForm.vue'
import AppearanceGroup from '@/components/settings/shared/AppearanceGroup.vue'
import AppearanceRange from '@/components/settings/appearance/AppearanceRange.vue'
import SettingsSwitch from '@/components/settings/shared/SettingsSwitch.vue'
import ContentBackdrop from '@/components/layout/ContentBackdrop.vue'
import { usePreferencesStore } from '@/stores/preferences'
import type { SwitchKey } from '@/desktop/preferences'

const preferences = usePreferencesStore()
const t = useUiText()
const pages = [
  { setting: 'showHome', label: 'settings.appearance.home', description: 'settings.appearance.homeHelp' },
  { setting: 'showLinks', label: 'settings.appearance.links', description: 'settings.appearance.linksHelp' },
] as const

function setVisibility(setting: SwitchKey | 'showHome', enabled: boolean) {
  if (setting !== 'showHome') void preferences.update([setting, enabled])
}
</script>

<template>
  <SettingsForm class="appearance-form" :title="t('settings.appearance.title')">
    <template #action>
      <button type="button" class="appearance-form__reset" @click="preferences.update(['appearance', 'default'])">{{ t('settings.appearance.restoreDefaults') }}</button>
    </template>
    <AppearanceGroup :title="t('settings.appearance.content')">
      <div class="appearance-preview" role="img" :aria-label="t('settings.appearance.contentPreview')">
        <ContentBackdrop />
        <div class="appearance-preview__sample" aria-hidden="true">
          <span class="sample-title"></span>
          <span class="sample-line"></span>
          <span class="sample-line sample-line--short"></span>
          <div class="sample-icons"><i v-for="index in 4" :key="index"></i></div>
        </div>
      </div>
      <AppearanceRange
        setting="contentOpacity" unit="%" :label="t('settings.appearance.opacity')"
        :description="t('settings.appearance.opacityHelp')"
      />
      <AppearanceRange
        setting="contentBlur" unit="px" :label="t('settings.appearance.blur')"
        :description="t('settings.appearance.blurHelp')"
      />
    </AppearanceGroup>
    <AppearanceGroup :title="t('settings.appearance.titlebar')">
      <AppearanceRange
        setting="titlebarHeight" unit="px" :label="t('settings.appearance.titlebarHeight')"
        :description="t('settings.appearance.titlebarHeightHelp')"
      />
    </AppearanceGroup>
    <AppearanceGroup :title="t('settings.appearance.pageVisibility')">
      <SettingsSwitch
        v-for="page in pages" :key="page.setting" :control="page.setting"
        :label="t(page.label)" :description="t(page.description)" :disabled="page.setting === 'showHome'"
        :checked="page.setting === 'showHome' || preferences.appearance[page.setting]"
        @change="setVisibility(page.setting, $event)"
      />
    </AppearanceGroup>
  </SettingsForm>
</template>

<style scoped>
.appearance-form__reset {
  padding: 0.375rem 0.875rem;
  border: 0;
  border-radius: 0.4375rem;
  background: light-dark(#b33f47, #c3464c);
  box-shadow: 0 2px 0 light-dark(#7f2931, #662f32);
  color: white;
  font-size: 0.8125rem;
  font-weight: 650;
}

.appearance-form__reset:hover {
  filter: brightness(1.09);
}

.appearance-preview {
  position: relative;
  display: grid;
  min-block-size: 6.5rem;
  max-block-size: 11rem;
  aspect-ratio: 8.6;
  inline-size: 100%;
  overflow: hidden;
  margin-block: calc(var(--group-inset) - 0.375rem) 0.25rem;
  border-radius: 0.625rem;
}

.appearance-preview__sample {
  position: relative;
  display: grid;
  align-content: center;
  justify-items: start;
  gap: clamp(0.375rem, 0.85cqi, 0.75rem);
  padding-inline: clamp(0.875rem, 2cqi, 2rem);
  background: linear-gradient(90deg, #15151a61 0%, #1918204d 50%, transparent 76%);
  pointer-events: none;
}

.sample-title, .sample-line {
  block-size: clamp(0.375rem, 0.75cqi, 0.6875rem);
  border-radius: 0.3rem;
  background: #ffffff45;
}

.sample-title {
  inline-size: 22%;
  block-size: clamp(0.625rem, 1.05cqi, 1rem);
  background: #ffffffe0;
}

.sample-line { inline-size: 58%; }
.sample-line--short { inline-size: 40%; }
.sample-icons { display: flex; gap: clamp(0.375rem, 0.7cqi, 0.625rem); margin-block-start: 0.125rem; }
.sample-icons i {
  inline-size: clamp(1.375rem, 2.6cqi, 2.375rem);
  aspect-ratio: 1;
  border: 1px solid #ffffff40;
  border-radius: 25%;
  background: #ffffff26;
}

</style>
