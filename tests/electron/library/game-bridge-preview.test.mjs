import assert from 'node:assert/strict'
import { mkdir, mkdtemp, realpath, rm, writeFile } from 'node:fs/promises'
import { registerHooks } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'
import { runtimeQuery } from '../fixtures/native.mjs'
import { renderSections, toolSections, validToolPath } from '../../../src/features/mods/toolPreview.ts'

// 仅补齐 Nuxt 解析的扩展名；实际错误提示仍由游戏导入模块提供。
const hook = registerHooks({ resolve(name, context, next) {
  return next(name === './error' && context.parentURL?.endsWith('/games/migoto.ts') ? './error.ts' : name, context)
} })
const {
  isMigotoModeAvailable, migotoDependency, migotoDeployed, migotoImporterLabel,
  migotoTargetIssue,
} = await import('../../../src/features/games/migoto.ts')
hook.deregister()

test('ProjectBunny 离线预览与宿主生成的可编辑项一致，未选择的键沿用模板', () => {
  const entry = '/Game Library/Any App.exe'
  assert.equal(renderSections(toolSections('dx12')), '')
  const settings = { foreground: false, input: true, optimize: true, shortCircuit: false, hunting: 2 }
  const actual = runtimeQuery('dx12-ini', { entry, settings })
  // 模板在前面已有 Hunting 节，宿主保留节顺序和等号周围的空格。
  const { Hunting, ...sections } = toolSections('dx12', settings)
  const preview = renderSections({ Hunting, ...sections })
  assert.equal(actual.slice(actual.indexOf('[Hunting]')).replaceAll(' = ', '='), preview)
  assert.match(preview, /\[Rendering\]\nmod_runtime_optimizations=1\nexpression_short_circuit=0\n/)
  // 关闭输入必须产生明确的 off，不能与未设置混淆。
  const inputOnly = { input: false }
  const partial = runtimeQuery('dx12-ini', { entry, settings: inputOnly })
  assert.ok(partial.replaceAll(' = ', '=').endsWith(renderSections(toolSections('dx12', inputOnly))))
  assert.match(partial, /hunting = 0\n\[Input\]\ninput = off/)
})

test('ReShade 预览与宿主共用默认目录、格式编号和预设副本名', async t => {
  // 宿主会验证目录权限和预设文件大小，全部使用临时文件。
  const base = await mkdtemp(join(tmpdir(), 'ssmt4 preview '))
  t.after(() => rm(base, { recursive: true, force: true }))
  const preset = join(base, '玩家预设.INI')
  await writeFile(preset, 'Techniques=Example\n')
  assert.equal(validToolPath(preset, '.ini'), true)
  // 覆盖未配置、显式留空和使用玩家目录三种状态。
  const defaults = { logging: true, performance: false, screenshots: '', effects: '', textures: '', preset: '' }
  const selected = { logging: false, performance: true, screenshots: base, effects: base, textures: base, preset, format: 'jpg' }
  for (const settings of [undefined, { ...defaults, format: 'png' }, { ...defaults, format: 'bmp' }, selected]) {
    const plan = runtimeQuery('reshade-settings', { base, settings })
    const preview = renderSections(toolSections('wwmi-dx12', settings))
    // 预设必须指向副本，避免本次会话改写玩家原件。
    assert.equal(preview, plan.content)
    assert.ok(!preview.includes(preset))
  }
  assert.equal(toolSections('wwmi-dx12', selected).GENERAL.PresetPath, 'SSMT4-Preset.ini')
})

test('ReShade 表单与宿主同时拒绝不能作为单个路径的设置', async t => {
  const base = await mkdtemp(join(tmpdir(), 'ssmt4-paths-'))
  t.after(() => rm(base, { recursive: true, force: true }))
  assert.equal(validToolPath('', '.ini'), true)
  assert.equal(validToolPath('/tmp/shader.fx'), true)
  assert.equal(validToolPath('/tmp/shader.fx', '.ini'), false)
  assert.equal(validToolPath('relative'), false)
  // 创建存在且可读的目录，防止把路径不存在的错误当作语法校验通过。
  for (const name of ['a,b', '%GAME%', 'a\nb', 'end ']) {
    const effects = join(base, name)
    await mkdir(effects)
    assert.equal(validToolPath(effects), false)
    assert.throws(() => runtimeQuery('reshade-settings', { base, settings: { effects } }), /着色器目录/)
  }
})

test('Overtone 预览只显示语言及开发者选项，宿主从资源登记添加库名', async () => {
  const library = await realpath(tmpdir())
  const pin = { game: 'custom_demo' }
  // 不支持的继承语言留给工具处理；显式设置优先于界面语言。
  for (const [language, settings] of [
    ['fr', undefined], ['zh-CN', undefined], ['en', { language: 'auto', developer: true }],
    ['en', { language: 'zh-CN', developer: false }],
  ]) {
    const actual = runtimeQuery('overtone-ini', { library, pin, language, settings })
    const preview = renderSections(toolSections('overtone', settings, language))
    assert.equal(actual.split('[Game.custom_demo]')[0].replaceAll('\r\n', '\n'), preview)
    assert.match(actual, /\[Game\.custom_demo\]\r\nLibrary=Z:/)
  }
})

test('导入器按当前能力及角色匹配来源，旧部署状态不授予新能力', () => {
  // 未同步能力清单的旧记录仍须显示历史部署，方便玩家撤销。
  const importer = { name: 'Custom', deployment: { library: 'old' }, dx12Deployments: ['overtone'], dx12Status: 'ready' }
  assert.equal(migotoDeployed('dx11', importer), true)
  assert.equal(migotoDeployed('overtone', importer), true)
  assert.equal(migotoDeployed('dx12', importer), false)
  assert.equal(migotoDeployed(undefined, importer), false)
  assert.equal(isMigotoModeAvailable('dx12', importer), false)
  assert.equal(migotoImporterLabel('dx12', importer), 'WWMI-DX12-RT · DX12')
  // 同一角色在不同协议下可以有不同的登记来源。
  const dependency = { role: 'projectbunny', source: 'plain' }
  importer.capabilities = [
    { mode: 'zzmidx12', workspace: 'dx12', dependencies: [{ role: 'projectbunny', source: 'adapter' }] },
    { mode: 'dx12', workspace: 'dx12', dependencies: [dependency] },
  ]
  assert.equal(migotoDependency('dx12', importer, 'projectbunny'), dependency)
  assert.equal(migotoDependency('zzmidx12', importer, 'projectbunny').source, 'adapter')
  assert.equal(migotoDependency('dx12', importer, 'library'), undefined)
  assert.equal(migotoDependency('dx11', importer, 'projectbunny'), undefined)
  assert.equal(migotoImporterLabel('dx12', importer), 'ProjectBunny · DX12')
  assert.equal(migotoImporterLabel('dx11', importer), 'Custom · DX11')
  assert.equal(migotoImporterLabel('overtone', importer), 'Overtone · DX12')
  assert.equal(migotoImporterLabel('dx11'), 'DX11')
  assert.equal(migotoImporterLabel('dx12'), 'DX12')
})

test('发行方入口只接受同一任务的关联本体，独立导入还需匹配模组任务', () => {
  // 两个编号转成 JS 数字会相等，必须保持原字符串比较。
  const jobId = '9007199254740993', other = '9007199254740992'
  const installed = { online: true, entryInPrefix: true, jobId }
  const imported = { associated: true, entry: 'bin/App.exe', state: 'ready', jobId }
  const required = 'game.launch.publisherBodyRequired'
  assert.equal(migotoTargetIssue({ online: true }, undefined), undefined)
  assert.equal(migotoTargetIssue(installed, imported), undefined)
  assert.equal(migotoTargetIssue(installed, { ...imported, jobId: other }), required)
  assert.equal(migotoTargetIssue(installed, { ...imported, entry: '  ' }), required)
  assert.equal(migotoTargetIssue(installed, { ...imported, state: 'changed' }), 'game.import.changedHint')
  const standalone = { ...imported, associated: false }
  assert.equal(migotoTargetIssue(installed, standalone), required)
  // 缺少启动器收据时，残留关联不能当作独立导入使用。
  const unavailable = 'game.launch.migotoUnavailable'
  assert.equal(migotoTargetIssue(undefined, imported, jobId), unavailable)
  assert.equal(migotoTargetIssue(undefined, standalone, other), unavailable)
  assert.equal(migotoTargetIssue(undefined, standalone, jobId), undefined)
  assert.equal(migotoTargetIssue(undefined, { ...standalone, state: 'offline' }, jobId), 'game.import.offlineHint')
})
