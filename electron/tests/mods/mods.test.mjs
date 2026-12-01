import assert from 'node:assert/strict'
import { access } from 'node:fs/promises'
import test from 'node:test'
import routeTable from '../../../src/assets/router/router.json' with { type: 'json' }
import { profileDefaults } from '../../../src/features/games/profile.ts'
import {
  applyLocalModFolderState,
  filterLocalMods,
  formatCompactCount,
  formatGameDataSubdir,
  isGameMigotoEnabled,
  modPreferenceDefaults,
  modWebsiteUrl,
  parseModPreferences,
  readModPreferences,
  resolveModCategoryLabel,
  resolveModFolderPath,
  resolveModSection,
  sortAndFilterRemoteMods,
  writeModPreferences,
} from '../../../src/features/mods/model.ts'
import { createPreviewLocalMods, createPreviewRemoteCatalog } from '../../../src/features/mods/preview.ts'

// 核对顶部导航栏入口配置：路由名称、路径、组件文件与语言键须保持一致。
test('路由表注册顶部栏 Mod 管理入口与对应视图文件', async () => {
  const modsRoute = routeTable.find(entry => entry.name === 'mods')
  assert.deepEqual(modsRoute, {
    name: 'mods',
    path: '/mods',
    component: 'ModsView.vue',
    navKey: 'app.navigation.mods',
  })
  // 确保路由器映射的视图文件真实存在，防止构建时路由校验失败。
  await access(new URL(`../../../src/views/${modsRoute.component}`, import.meta.url))
})

// 验证路由参数回退、原生模式禁用 3DMigoto 判定以及游戏任务目录拼接。
test('Mod 分区参数解析与游戏 3DMigoto 启用判断正确处理边界值', () => {
  assert.equal(resolveModSection('local'), 'local')
  assert.equal(resolveModSection('remote'), 'remote')
  assert.equal(resolveModSection('settings'), 'settings')
  // 非法或缺失分区查询参数统一回退到默认本地管理页。
  assert.equal(resolveModSection('unknown'), 'local')
  assert.equal(resolveModSection(undefined), 'local')

  const protonEnabled = profileDefaults('genshin-impact', '原神')
  protonEnabled.launch.migotoEnabled = true
  assert.equal(isGameMigotoEnabled(protonEnabled), true)

  // Linux 原生模式不走 Bridge，即使开启开关也不计入启用 3DMigoto。
  const nativeMode = profileDefaults('genshin-impact', '原神')
  nativeMode.launch.migotoEnabled = true
  nativeMode.runtime.mode = 'native'
  assert.equal(isGameMigotoEnabled(nativeMode), false)

  assert.equal(isGameMigotoEnabled(null), false)
  // 拼接路径时移除末尾斜杠并在缺少任务号时返回空字符串。
  assert.equal(formatGameDataSubdir('/data/ssmt4/', '42', 'Mod'), '/data/ssmt4/Game/42/Mod')
  assert.equal(formatGameDataSubdir('/data/ssmt4', undefined, 'ShaderFixes'), '')
})

// 验证本地与远程列表筛选、排序及 Mod 管理页面偏好的校验和持久化。
test('本地与远程 Mod 列表筛选排序及偏好存储正确工作', () => {
  const local = [
    { id: '1', name: 'Zeta Mod', relativePath: 'Zeta/mod.ini', enabled: true, author: 'Bob' },
    { id: '2', name: 'Alpha Mod', relativePath: 'Alpha/mod.ini', enabled: false, author: 'Alice' },
  ]
  assert.deepEqual(filterLocalMods(local, { query: '', filter: 'enabled' }).map(item => item.id), ['1'])
  assert.deepEqual(filterLocalMods(local, { query: '', filter: 'disabled' }).map(item => item.id), ['2'])
  assert.deepEqual(filterLocalMods(local, { query: '', filter: 'all', sort: 'status' }).map(item => item.id), ['1', '2'])
  assert.deepEqual(filterLocalMods(local, { query: '', filter: 'all', sort: 'name' }).map(item => item.id), ['2', '1'])

  const remote = [
    { id: 'a', name: 'A', summary: 'First', author: 'U1', category: 'character', source: 'gamebanana', downloads: 10, likes: 50, updatedAt: '2026-10-01' },
    { id: 'b', name: 'B', summary: 'Second', author: 'U2', category: 'ui', source: 'gamebanana', downloads: 200, likes: 20, updatedAt: '2026-11-01' },
  ]
  assert.deepEqual(sortAndFilterRemoteMods(remote, { query: '', category: 'all', sort: 'downloads' }).map(item => item.id), ['b', 'a'])
  assert.deepEqual(sortAndFilterRemoteMods(remote, { query: '', category: 'all', sort: 'likes' }).map(item => item.id), ['a', 'b'])
  assert.deepEqual(sortAndFilterRemoteMods(remote, { query: 'second', category: 'ui', sort: 'latest' }).map(item => item.id), ['b'])

  // 校验偏好解析能安全过滤非法枚举和错误类型的字段。
  const parsed = parseModPreferences({ defaultFilter: 'bad', localSort: 'name', showModDetails: false })
  assert.deepEqual(parsed, { ...modPreferenceDefaults(), localSort: 'name', showModDetails: false })

  const store = new Map()
  const storage = {
    getItem: key => store.get(key) ?? null,
    setItem: (key, value) => store.set(key, value),
  }
  const saved = writeModPreferences({ ...modPreferenceDefaults(), defaultRemoteSource: 'github' }, storage)
  assert.equal(saved.defaultRemoteSource, 'github')
  assert.equal(readModPreferences(storage).defaultRemoteSource, 'github')
})

// 验证列表展示新增的来源筛选、外链校验、目录推导以及示例预览与状态切换工具函数。
test('远程来源筛选、外链校验及本地目录状态工具正确工作', () => {
  const sampleRemote = createPreviewRemoteCatalog({
    game: { id: 'honkai-star-rail', name: 'Star Rail', revision: '1', iconPath: '', backgroundPath: '', hasBackground: false },
    displayName: '崩坏：星穹铁道',
    importer: { id: 'srmi', name: 'SRMI', repo: 'SpectrumQT/SRMI-Package', gameId: 'honkai-star-rail', options: {} },
    migotoEnabled: true,
    runtimeMode: 'proton',
    profileLoaded: true,
  })
  assert.ok(sampleRemote.length >= 4)
  assert.ok(sampleRemote.every(item => modWebsiteUrl(item)?.startsWith('https://')))

  // 按 GitHub 来源筛选时，应匹配对应导入器仓库网页链接。
  const githubItems = sortAndFilterRemoteMods(sampleRemote, { query: '', source: 'github', category: 'all', sort: 'latest' })
  assert.ok(githubItems.length >= 1)
  assert.ok(githubItems.every(item => item.source === 'github'))
  assert.ok(githubItems.some(item => modWebsiteUrl(item)?.includes('SpectrumQT/SRMI-Package')))

  // 危险协议、携带凭据或畸形网址均须被安全校验拒绝。
  assert.equal(modWebsiteUrl({ websiteUrl: 'javascript:alert(1)' }), null)
  assert.equal(modWebsiteUrl({ websiteUrl: 'https://user:pass@gamebanana.com/mods' }), null)
  assert.equal(modWebsiteUrl({ websiteUrl: 'https://gamebanana.com/mods' }), 'https://gamebanana.com/mods')

  // 校验列表下载数/点赞数紧凑格式化边界。
  assert.equal(formatCompactCount(0), '0')
  assert.equal(formatCompactCount(840), '840')
  assert.equal(formatCompactCount(1560), '1.6k')
  assert.equal(formatCompactCount(18420), '18k')

  // 校验受管根目录及 Mod/.Mod 相对路径拼接规则。
  assert.equal(resolveModFolderPath('/data/Game/42/Mod/', 'Mod/CleanHUD'), '/data/Game/42/Mod/CleanHUD')
  assert.equal(resolveModFolderPath('/data/Game/42/Mod', '.Mod/AltOutfit'), '/data/Game/42/.Mod/AltOutfit')
  assert.equal(resolveModFolderPath('', 'Mod/CleanHUD'), '')

  const previewLocal = createPreviewLocalMods()
  const disabledOne = applyLocalModFolderState(previewLocal, ['preview-local-hud'], false)
  assert.equal(disabledOne[0].enabled, false)
  assert.equal(disabledOne[0].relativePath, '.Mod/CleanHUD')
  // 散装 INI 等不可操作条目在批量切换时保持原状态不变。
  const untouchedLoose = applyLocalModFolderState(disabledOne, ['preview-local-loose'], false)
  assert.equal(untouchedLoose.find(item => item.id === 'preview-local-loose')?.enabled, true)

  assert.equal(resolveModCategoryLabel('ui', key => key), 'mods.remote.categories.ui')
  assert.equal(resolveModCategoryLabel('custom', key => key), 'custom')
})
