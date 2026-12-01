<script setup lang="ts">
import 'daisyui/components/list.css'
import { ElRadio, ElRadioGroup } from 'element-plus/es/components/radio/index'
import 'element-plus/es/components/radio-group/style/css'
import AppIcon from '@/components/icons/AppIcon.vue'
import { usePreferencesStore, type Language } from '@/stores/preferences'

defineProps<{ version: string }>()

const t = useUiText()
const preferences = usePreferencesStore()
const { baseURL, cdnURL } = useRuntimeConfig().app
// 静态桌面由 index.html 加载，相对资源地址不能退回到文件系统根目录。
const logo = `${cdnURL || baseURL}icon.png`
const choices = [
  { value: 'zh-CN', label: 'settings.general.languageZhCn' },
  { value: 'en', label: 'settings.general.languageEn' },
] as const
const features = [
  { key: 'games', icon: 'grid' },
  { key: 'compatibility', icon: 'layers' },
  { key: 'environment', icon: 'cpu' },
  { key: 'mods', icon: 'box' },
  { key: 'resources', icon: 'download' },
  { key: 'diagnostics', icon: 'search' },
] as const

// 和通用设置共用写入与失败回退；偏好队列保证顺序，不必让单选项失去键盘焦点。
const language = computed({
  get: () => preferences.values.language,
  set: (value: Language) => { void preferences.update(['language', value]) },
})
</script>

<template>
  <div class="welcome">
    <header>
      <img :src="logo" alt="" width="48" height="48" />
      <h1 id="welcome-heading">{{ t('onboarding.welcome.title') }}</h1>
    </header>
    <p class="description">{{ t('onboarding.welcome.description') }}</p>
    <div class="language-row">
      <h2 id="welcome-language">{{ t('onboarding.welcome.language') }}</h2>
      <ElRadioGroup v-model="language" name="welcome-language" size="large" aria-labelledby="welcome-language">
        <ElRadio v-for="choice in choices" :key="choice.value" :value="choice.value" :lang="choice.value">
          {{ t(choice.label) }}
        </ElRadio>
      </ElRadioGroup>
    </div>

    <section class="overview" aria-labelledby="welcome-overview">
      <h2 id="welcome-overview">{{ t('onboarding.welcome.overview') }}</h2>
      <dl>
        <div>
          <dt>{{ t('onboarding.welcome.overview.versionLabel') }}</dt>
          <dd><bdi>{{ version }}</bdi></dd>
        </div>
        <div>
          <dt>{{ t('onboarding.welcome.overview.platformLabel') }}</dt>
          <dd>Linux x86_64</dd>
        </div>
        <div>
          <dt>{{ t('onboarding.welcome.overview.configLabel') }}</dt>
          <dd>{{ t('onboarding.welcome.overview.config') }}</dd>
        </div>
        <div>
          <dt>{{ t('onboarding.welcome.overview.durationLabel') }}</dt>
          <dd>{{ t('onboarding.welcome.overview.duration') }}</dd>
        </div>
      </dl>
    </section>

    <section class="features" aria-labelledby="welcome-features">
      <h2 id="welcome-features">{{ t('onboarding.welcome.features') }}</h2>
      <ul class="list" role="list">
        <li v-for="{ key, icon } in features" :key="key" class="list-row">
          <AppIcon :name="icon" />
          <div>
            <h3>{{ t(`onboarding.welcome.features.${key}`) }}</h3>
            <p>{{ t(`onboarding.welcome.features.${key}.description`) }}</p>
          </div>
        </li>
      </ul>
    </section>
  </div>
</template>

<style scoped>
.welcome {
  /* 应用按 data-theme 切换配色，Element Plus 单选组沿用同一套主题变量。 */
  --el-text-color-regular: var(--text);
  --el-color-primary: var(--focus);
  --el-fill-color-blank: var(--surface);
}

h2 { margin: 0; font-size: 1rem; font-weight: 600; }
header { display: flex; align-items: center; gap: 0.75rem; }
header img { flex: none; border-radius: 0.5rem; }
h1 { margin: 0; font-size: clamp(1.25rem, 2vw, 1.625rem); line-height: 1.3; }
.description { margin: 1rem 0 var(--welcome-description-gap, 2.25rem); color: var(--muted); }
.language-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 1.5rem;
  padding-block: 0.875rem;
  border-block: 1px solid var(--surface-border);
}

.overview { margin-block-start: 2rem; }
.overview dl {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 15.5rem), 1fr));
  gap: 0.875rem 1.5rem;
  margin: 0.75rem 0 0;
  padding: 1rem 1.25rem;
  border: 1px solid var(--surface-border);
  border-radius: 0.375rem;
  background: var(--sidebar);
}
.overview dt { color: var(--muted); font-size: 0.8125rem; }
.overview dd { margin: 0.25rem 0 0; }

.features { margin-block-start: 2rem; }
.features .list {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 16.5rem), 1fr));
  column-gap: 1.5rem;
  margin: 0.75rem 0 0;
  padding: 0;
}
.features .list-row { gap: 0.625rem; padding: 0.75rem 0; border-block-start: 1px solid var(--surface-border); }
.features .list-row::after { content: none; }
.features svg { inline-size: 1.125rem; block-size: 1.125rem; margin-block-start: 0.125rem; color: var(--focus); }
.features h3 { margin: 0; font-size: 0.875rem; font-weight: 600; }
.features p { margin: 0.25rem 0 0; color: var(--muted); }
</style>
