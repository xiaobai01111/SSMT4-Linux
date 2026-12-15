import { parse } from 'smol-toml'
import { readFile, rename, writeFile } from 'node:fs/promises'
import type { Server } from 'node:net'
import { addTemplate, createResolver, resolveFiles } from 'nuxt/kit'
import type { Nuxt } from 'nuxt/schema'
import ts from 'typescript'
import { runtimeBuildData } from './src/shared/toml.ts'
import { translate } from './src/shared/translate.ts'
import { windowScripts } from './scripts/build/windowScripts.ts'
import { validateRoutes } from './src/router/validate.ts'

const { resolve } = createResolver(import.meta.url)
const viewsDir = resolve('./src/views')
const routeTablePath = resolve('./src/assets/router/router.toml')

// 独立窗口没有模块加载器。保留经典脚本的作用域和加载顺序，产物只写入构建目录。
async function windowScript(source: string) {
  const fileName = resolve('src', source)
  const code = await readFile(fileName, 'utf8')
  // Preserve 会擦除类型导入，避免引入 CommonJS 包装或空的 export 语句。
  return ts.transpileModule(code, {
    fileName, compilerOptions: { module: ts.ModuleKind.Preserve, target: ts.ScriptTarget.ESNext },
  }).outputText
}

function prepareWindows(nuxt: Nuxt) {
  for (const [name, source] of Object.entries(windowScripts)) {
    nuxt.runWithContext(() => addTemplate({
      filename: `windows/${name}`, write: true,
      getContents: () => windowScript(source),
    }))
  }
  return setStartupMark(nuxt)
}

async function setStartupMark(nuxt: Nuxt) {
  // 编译页和 SPA 加载层使用同一份动画；此时不能依赖客户端样式或资源请求。
  const orbit = (await readFile(resolve('./src/assets/startupOrbit.svg'), 'utf8')).trim()
  const render = nuxt.options.devServer.loadingTemplate
  const renderStartup = (status: Parameters<typeof render>[0]) => render(status)
    // 着色器按插槽定位，外层按钮触发波纹；只替换插槽里的 SVG 和按钮的无障碍名称。
    .replace(
      /(<span\b[^>]*\bid="nuxt-logo-slot"[^>]*>)\s*<svg\b[^>]*>[\s\S]*?<\/svg>/,
      (_match, slot: string) => slot + orbit,
    )
    .replace('aria-label="Nuxt"', `aria-label="${translate('zh-CN', 'app.startup.activateRipple')}"`)

  nuxt.options.devServer.loadingTemplate = renderStartup
  // iframe 内的动画不负责页面导航，移除独立编译页专有的重载探针。
  const animation = renderStartup({ loading: 'SSMT4-Linux' })
    .replace(/<script>if\(!window\.frameElement\)[\s\S]*?<\/script>/, '')
    .replaceAll('&', '&amp;').replaceAll('"', '&quot;')
  // 放在 Vue 挂载根外，由 Nuxt 在初始路由的 Suspense 结束时移除。
  const template = nuxt.runWithContext(() => addTemplate({ filename: 'startup.html', write: true, getContents: () => `
    <style>
      #__nuxt-loader { position: fixed; inset: 0; z-index: 2147483647; display: grid; place-items: center; color-scheme: light dark; color: light-dark(#00a86a, #00dc82); background: light-dark(white, black); }
      #__nuxt-loader > svg { width: min(10vw, 68px); }
      #__nuxt-loader > iframe { position: absolute; inset: 0; width: 100%; height: 100%; border: 0; }
      body:has(> #__nuxt-loader) > #__nuxt { visibility: hidden; }
    </style>
    ${orbit}
    <iframe title="SSMT4-Linux" sandbox="allow-scripts" srcdoc="${animation}"></iframe>
  ` }))
  nuxt.options.spaLoadingTemplate = template.dst
}

async function readRouteTable(): Promise<unknown> {
  try {
    // 开发时重载配置需要读到刚保存的路由表。
    const source = await readFile(routeTablePath, 'utf8')
    return parse(source).routes
  } catch (cause) {
    throw new Error(`加载路由表失败（${routeTablePath}）`, { cause })
  }
}

async function validateConfiguredRoutes() {
  const [routes, files] = await Promise.all([
    readRouteTable(),
    resolveFiles(viewsDir, '**/*.vue'),
  ])
  // 扫描结果是绝对路径，路由表用的是相对于 src/views 的组件文件名。
  const views = new Set(files.map(file => file.slice(viewsDir.length + 1)))
  validateRoutes(routes, views)
}

// 端口被占用时 Nuxt 可另选端口，桌面宿主只读取本次监听成功后的地址。
async function reportDesktopPort(server: Server) {
  const file = process.env.SSMT4_DEV_READY
  if (!file) return
  const address = server.address()
  if (!address || typeof address === 'string' || address.address !== '127.0.0.1') {
    throw new Error('桌面开发服务需要 IPv4 回环监听地址')
  }
  try {
    await writeFile(file + '.tmp', String(address.port))
    await rename(file + '.tmp', file)
  } catch (cause) {
    throw new Error('向 Rust 宿主报告开发端口失败', { cause })
  }
}

const config = defineNuxtConfig({
  ssr: false,
  // Electron 通过 file:// 打开 index.html，静态资源须以该文件所在目录为基准加载。
  app: {
    cdnURL: './',
    head: {
      title: 'SSMT4-Linux',
      link: [{ rel: 'icon', type: 'image/png', href: './icon.png' }],
    },
  },
  compatibilityDate: '2025-07-15',
  devtools: { enabled: false },
  $development: {
    devtools: { enabled: true },
    // 桌面开发时让客户端与服务端共用一个 Vite 服务，保留热更新和调试工具。
    experimental: { viteEnvironmentApi: Boolean(process.env.SSMT4_DEV_READY) },
  },
  experimental: { spaLoadingTemplateLocation: 'body' },
  vite: {
    // 构建和开发预览使用同一组按索引校验的运行声明，表单不能读到未登记的本地文件。
    define: { __SSMT4_RUNTIME__: runtimeBuildData() },
    // 编译开发服务器时预热实际首屏；向导仍按需加载，但预先发现其依赖，避免二次打包。
    server: { warmup: { clientFiles: ['src/main.ts', 'src/App.vue', 'src/views/HomeView.vue'].map(file => resolve(file)) } },
    optimizeDeps: { entries: [resolve('./src/components/onboarding/OnboardingWizard.vue')] },
  },
  srcDir: 'src/',
  imports: { dirs: ['composables/**'] },
  pinia: { storesDirs: ['stores/**'] },
  typescript: {
    // Electron 作为间接依赖只提供官方类型，避免 pnpm 将下载器放在系统命令之前。
    tsConfig: { compilerOptions: { types: ['@ssmt4/electron-types'] } },
    nodeTsConfig: { compilerOptions: { types: ['node'] } },
  },
  modules: ['@pinia/nuxt'],
  plugins: ['~/main'],
  pages: true,
  router: { options: { hashMode: true } },
  watch: ['../resource/Runtime/**/*.toml', 'router/index.ts', 'router/validate.ts', 'assets/router/router.toml', ...Object.values(windowScripts)],
  hooks: { 'modules:done': validateConfiguredRoutes, ready: prepareWindows, listen: reportDesktopPort },
})

// Nuxt CLI 从本文件的默认导出读取构建配置。
//noinspection JSUnusedGlobalSymbols
export default config
