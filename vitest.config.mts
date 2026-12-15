import { fileURLToPath } from 'node:url'
import vue from '@vitejs/plugin-vue'
import { defineConfig } from 'vitest/config'
import { runtimeBuildData } from './src/shared/toml.ts'

export default defineConfig({
  plugins: [vue()],
  resolve: { alias: { '@': fileURLToPath(new URL('./src', import.meta.url)) } },
  // 组件用例模拟 Electron 客户端；这里不会改变 Nuxt 构建的客户端标记。
  define: { 'import.meta.client': 'true', __SSMT4_RUNTIME__: runtimeBuildData() },
  test: {
    // 保留 Electron 的 Node 测试入口，只在 DOM 环境执行组件用例。
    include: ['tests/components/**/*.test.ts'],
    environment: 'happy-dom',
    // 组件通知走真实 DOM；样式入口留给 Vite，避免交给 Node 直接加载 CSS。
    server: { deps: { inline: [/element-plus\/es\/components\/.*\/style\/css\.mjs$/] } },
    coverage: {
      provider: 'v8',
      // 把尚未挂载的 Vue 文件也计入报告，不把少数组件的结果当成全量覆盖率。
      include: ['src/**/*.vue'],
      reporter: ['text', 'json-summary', 'html'],
      // 某个用例失败时也保留本次覆盖明细，便于区分门槛差距和运行失败。
      reportOnFailure: true,
      thresholds: {
        // 全局保留未覆盖文件，同时约束已有专门场景的组件。
        lines: 80,
        'src/components/downloads/DownloadConfigSettings.vue': { lines: 70 },
        'src/components/downloads/InstallerConfirmation.vue': { lines: 70 },
        'src/components/games/profile/GameLaunchSettings.vue': { lines: 70 },
        'src/components/games/install/GameReleasePicker.vue': { lines: 80, statements: 80, functions: 80, branches: 70 },
        'src/components/settings/diagnostics/LogConfig.vue': { lines: 70 },
        'src/components/settings/maintenance/cache/CacheCleanupActions.vue': { lines: 70 },
        'src/components/settings/maintenance/cache/CachePolicySettings.vue': { lines: 70 },
      },
    },
  },
})
