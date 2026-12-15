import assert from 'node:assert/strict'
import { access } from 'node:fs/promises'
import test from 'node:test'
import { routeDefinitions as routeTable } from '../../../src/router/index.ts'
import { profileDefaults } from '../../../src/features/games/profile.ts'
import {
  applyLocalModFolderState,
  filterLocalMods,
  formatGameDataSubdir,
  isGameMigotoEnabled,
  modPreferenceDefaults,
  parseModPreferences,
  resolveModCategoryLabel,
  resolveModFolderPath,
  resolveModSection,
} from '../../../src/features/mods/model.ts'
import { createPreviewLocalMods, readPreviewPreferences, savePreviewPreferences } from '../../../src/features/mods/preview.ts'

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
  assert.equal(resolveModSection('overtone'), 'local')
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
  assert.equal(formatGameDataSubdir('/data/ssmt4/', '42', 'Mod/DX11/Mods'), '/data/ssmt4/Game/42/Mod/DX11/Mods')
  assert.equal(formatGameDataSubdir('/data/ssmt4', undefined, 'Mod/DX12/ShaderFixes'), '')
})

// 验证本地列表筛选、排序及 Mod 管理页面偏好的校验和持久化。
test('本地 Mod 筛选排序及旧来源偏好存储正确工作', () => {
  const local = [
    { id: '1', name: 'Zeta Mod', relativePath: 'Zeta/mod.ini', enabled: true, author: 'Bob' },
    { id: '2', name: 'Alpha Mod', relativePath: 'Alpha/mod.ini', enabled: false, author: 'Alice' },
  ]
  assert.deepEqual(filterLocalMods(local, { query: '', filter: 'enabled' }).map(item => item.id), ['1'])
  assert.deepEqual(filterLocalMods(local, { query: '', filter: 'disabled' }).map(item => item.id), ['2'])
  assert.deepEqual(filterLocalMods(local, { query: '', filter: 'all', sort: 'status' }).map(item => item.id), ['1', '2'])
  assert.deepEqual(filterLocalMods(local, { query: '', filter: 'all', sort: 'name' }).map(item => item.id), ['2', '1'])

  // 校验偏好解析能安全过滤非法枚举和错误类型的字段。
  const parsed = parseModPreferences({ defaultFilter: 'bad', localSort: 'name', showModDetails: false })
  assert.deepEqual(parsed, { ...modPreferenceDefaults(), localSort: 'name', showModDetails: false })

  const store = new Map<string, string>()
  const storage: Pick<Storage, 'getItem' | 'setItem'> = {
    getItem: key => store.get(key) ?? null,
    setItem: (key, value) => store.set(key, value),
  }
  const saved = savePreviewPreferences(modPreferenceDefaults(), { defaultRemoteSource: 'github' }, storage)
  assert.equal(saved.defaultRemoteSource, 'github')
  assert.equal(readPreviewPreferences(storage).defaultRemoteSource, 'github')
})

test('本地 Mod 目录状态工具正确工作', () => {
  // 校验受管根目录和禁用包的相对路径拼接规则。
  assert.equal(resolveModFolderPath('/data/Game/42/Mod/DX11/Mods/', 'Mod/DX11/Mods/CleanHUD'), '/data/Game/42/Mod/DX11/Mods/CleanHUD')
  assert.equal(resolveModFolderPath('/data/Game/42/Mod/DX11/Mods', 'Mod/DX11/Mods/.Mods/AltOutfit.disable'), '/data/Game/42/Mod/DX11/Mods/.Mods/AltOutfit.disable')
  assert.equal(resolveModFolderPath('', 'Mod/DX11/Mods/CleanHUD'), '')

  const previewLocal = createPreviewLocalMods()
  const disabledOne = applyLocalModFolderState(previewLocal, ['preview-local-hud'], false)
  assert.equal(disabledOne[0]?.enabled, false)
  assert.equal(disabledOne[0]?.relativePath, 'Mod/DX11/Mods/.Mods/CleanHUD.disable')
  // 散装 INI 等不可操作条目在批量切换时保持原状态不变。
  const untouchedLoose = applyLocalModFolderState(disabledOne, ['preview-local-loose'], false)
  assert.equal(untouchedLoose.find(item => item.id === 'preview-local-loose')?.enabled, true)

  assert.equal(resolveModCategoryLabel('ui', key => key), 'mods.remote.categories.ui')
  assert.equal(resolveModCategoryLabel('custom-category', key => key), 'custom-category')
})
