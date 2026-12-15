import assert from 'node:assert/strict'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import test from 'node:test'
import { bindGameProfiles } from '../../../electron/ipc/library/game-profiles.mjs'
import { requestNative } from '../../../electron/transport/native.mjs'
import { ipcWindow } from '../fixtures/coverage-ipc.mjs'
import preload from '../fixtures/coverage-preload.cjs'
import { host } from '../fixtures/native.mjs'
import { translate } from '../../../src/shared/translate.ts'
import { describeInstalledVersion } from '../../../src/features/games/installVersion.ts'
import {
  parseProfile, patchDesktopProfile, profileDefaults, profileFilename, profileFileText, profileKey, profileToml, readDesktopProfile,
} from '../../../src/features/games/profile.ts'

test('导入草稿可以改名，不改当前游戏的身份，也不沿用其他游戏的默认值', () => {
  const original = profileDefaults('library-a', '甲')
  const imported = parseProfile('{"info":{"configName":"新/名称"},"launch":{"env":[{"key":"TOKEN","value":"a:b"}]}}', original)
  assert.equal(imported.info.displayName, '甲')
  assert.equal(original.info.configName, 'library-a')
  assert.equal(profileFilename(imported.info.configName), '新_名称.toml')
  // 同一 JSON 在另一个游戏下使用该游戏的缺省名称；空白浏览器预览也有独立命名空间。
  const legacy = parseProfile('{"info":{"version":"2"}}', profileDefaults('library-b', '乙'))
  assert.equal(legacy.info.displayName, '乙')
  assert.equal(Object.hasOwn(legacy.info, 'version'), false)
  assert.notEqual(profileKey(), profileKey('preview'))
  assert.deepEqual(imported.launch.env, [{ key: 'TOKEN', value: 'a:b' }])
})

test('错误分组、不可往返的数值及非媒体字段都不能作为配置导入', () => {
  const defaults = profileDefaults('demo', '示例')
  // 防止无效数组被解释成变量、把私有字段当图片或把 Infinity 再次导出成 null。
  for (const json of ['[]', '{"launch":{"env":{}}}', '{"info":{"backgroundType":"configName"}}', '{"runtime":{"dxvk":{"maxFps":1e400}}}']) {
    assert.throws(() => parseProfile(json, defaults))
  }
  // 未知键不进入配置，更不能让 JSON 的 __proto__ 字段变成对象原型。
  const safe = parseProfile('{"__proto__":{"extra":true},"info":{"icon":"","extra":true}}', defaults)
  assert.equal(Object.hasOwn(safe, '__proto__'), false)
  assert.equal(Object.hasOwn(safe.info, 'extra'), false)
})

test('TOML 导入拒绝空文档、损坏编码和重复键，错误信息不回显正文', async () => {
  const defaults = profileDefaults('draft', 'Demo')
  for (const text of ['', '# only a comment', '[launch]\nargs = "PRIVATE"\nargs = "later"', '[info]\nfit = 1', '[launch]\nnewField = 1']) {
    assert.throws(() => parseProfile(text, defaults), cause => !cause.message.includes('PRIVATE'))
  }
  // 不能在读取时将无效字节替换成普通字符，也不能将过大文件当作有效草稿。
  await assert.rejects(profileFileText(new File([Uint8Array.of(0xff)], 'invalid.toml')))
  await assert.rejects(profileFileText(new File([new Uint8Array(8 * 1024 * 1024 + 1)], 'large.toml')))
})

test('受管目录布局改变不会重写已保存的自定义 Proton 绝对路径', () => {
  const defaults = profileDefaults('demo', '示例')
  const directory = '/home/player/.SSMT4-Linux/proton/ge.1.2'
  // 自定义路径是用户偏好；即使文本和旧受管路径相同，也不可当作登记记录迁移。
  const json = JSON.stringify({ runtime: { proton: { version: 'custom', directory } } })
  const profile = parseProfile(json, defaults)
  assert.equal(profile.runtime.proton.version, 'custom')
  assert.equal(profile.runtime.proton.directory, directory)
})

test('安装版本只使用登记，读取失败和离线不同于未安装', () => {
  // 使用实际词典，验证状态文本已本地化，登记的版本未被改写。
  const versionText = (status, readError = '', reading = false) =>
    describeInstalledVersion({ status, readError, reading }, (key, params) => translate('zh-CN', key, params))
  const absent = { installed: null, error: null }
  const installed = { version: '1.2.3', online: true }
  assert.equal(versionText(null, '', true), '正在读取安装状态…')
  assert.equal(versionText(null, '连接失败'), '无法读取游戏安装状态。')
  assert.equal(versionText({ ...absent, error: '无法读取来源' }), '未安装')
  assert.equal(versionText(absent), '未安装')
  assert.equal(versionText({ installed, error: '无法读取来源' }, '', true), '1.2.3')
  assert.equal(versionText({ installed: { ...installed, online: false } }), '1.2.3 · 已登记，目录离线或文件不完整')
  assert.equal(versionText({ installed: { ...installed, version: '' } }), '未知')
  assert.equal(describeInstalledVersion({ status: { installed: { ...installed, version: 'a{version}', online: false } }, readError: '', reading: false },
    (key, params) => translate('en', key, params)), "a{version} · Registered installation · directory offline or files incomplete")
})

function profileWindow(root) {
  // 仅替换 Chromium 的收发端点，每个窗口保留自己的主帧和预加载接口。
  const { contents, page, invoke } = ipcWindow()
  bindGameProfiles(contents, page, { root })
  const { renderer, ssmt4Desktop } = preload.loadPreload(new URL('../../../electron/preload.cjs', import.meta.url))
  renderer.invoke = invoke
  return ssmt4Desktop.gameProfiles
}

async function profileWindows(t) {
  const root = await mkdtemp(join(tmpdir(), 'ssmt4-profile-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  // 显式清空开发会话变量。开发模式的数据库跟随资源树，不受 HOME 约束。
  t.mock.property(process, 'env', {
    HOME: root, SSMT4_HOST_BINARY: host, PATH: process.env.PATH,
  })
  const { active } = await requestNative(root, ['storage-bootstrap'], { hostOnly: true })
  // 先核实宿主实际解析的两个根目录，再允许任何窗口写入游戏档案。
  assert.equal(active.config, join(root, '.SSMT4-Linux', 'config'))
  assert.equal(active.data, join(root, '.SSMT4-Linux'))
  // 用虚构游戏登记，测试不依赖当前工作树资源或某一款游戏。
  const id = 'profile-fixture'
  using db = new DatabaseSync(join(active.config, 'ssmt4.sqlite3'))
  const insert = db.prepare("INSERT INTO game_resources VALUES(?, ?, ?, 1, '', '', '', '[]', '', '', '')")
  assert.equal(insert.run(id, id, id).changes, 1)
  // 用旧版精简记录模拟页面无法表示的扩展字段，普通编辑必须保留它们。
  const initial = {
    info: { displayName: 'old', future: 1 },
    launch: { args: '--original', future: true, env: [{ key: 'FIXTURE', value: 'ok', extension: 1 }] },
    runtime: { dxvk: { extension: 'keep' } }, extension: { version: 2 },
  }
  const seeded = await requestNative(root, ['ui-game-profile', 'save', id], { hostOnly: true, input: JSON.stringify(initial) })
  assert.deepEqual(seeded, initial)
  const settings = profileWindow(root)
  const other = profileWindow(root)
  const previous = globalThis.window
  globalThis.window = { ssmt4Desktop: { gameProfiles: other } }
  t.after(() => {
    if (previous === undefined) delete globalThis.window
    else globalThis.window = previous
  })
  const defaults = profileDefaults(id, 'fixture')
  // 编辑页只持有模型支持的草稿字段，原始快照单独传递，不能充当写入内容。
  const save = (bridge, expected, change) => {
    const draft = parseProfile(JSON.stringify(expected), defaults)
    change?.(draft)
    return bridge.save(id, JSON.stringify({ expected, draft, defaults, replace: [] }))
  }
  assert.deepEqual(await settings.read(id), { value: initial })
  return { settings, other, id, defaults, save, initial }
}

test('导出的 TOML 在桌面和网页中无损导入，旧 JSON 仍可读取，两者均不自动保存', async t => {
  const { settings, id, defaults, initial } = await profileWindows(t)
  const draft = structuredClone(defaults)
  draft.info.displayName = '游戏 #1'
  draft.launch.args = 'path="C:\\Games\\Demo"'
  draft.launch.env = [{ key: 'SAMPLE', value: 'a=b\nsecond' }, { key: 'SAMPLE', value: '' }]
  const source = profileToml(draft)
  assert.match(source, /\[\[launch\.env\]\]/)
  // 顺序和空行不能在转成 TOML 时被合并成键值表。
  assert.deepEqual(parseProfile(source, defaults), draft)
  assert.deepEqual(await settings.importDraft(id, source), { value: draft })
  const legacy = JSON.stringify(draft)
  const imported = await settings.importDraft(id, legacy)
  assert.deepEqual(imported, { value: draft })
  const invalid = await settings.importDraft(id, '[launch]\nnewField = 1')
  assert.ok(invalid.error)
  assert.deepEqual(await settings.read(id), { value: initial })
})

test('两个窗口交错保存时拒绝旧检查和同字段冲突，改名保留新参数、Mod 设置和扩展字段', async t => {
  const { settings, other, id, defaults, save, initial } = await profileWindows(t)
  const enable = base => patchDesktopProfile(id, { base, defaults }, { migotoEnabled: true, migotoMode: 'dx12' })
  // 等另一窗口先提交才发出快捷操作，单纯按顺序排队写入也会碰到这个时序。
  const checked = await readDesktopProfile(id, defaults)
  const updated = { ...initial, launch: { ...initial.launch, args: '--new' } }
  const changed = await save(settings, initial, draft => { draft.launch.args = '--new' })
  assert.deepEqual(changed, { value: { profile: updated, conflict: false } })
  const rejected = await enable(checked)
  assert.equal(rejected.conflict, true)
  assert.equal(rejected.profile.launch.args, '--new')
  assert.deepEqual(await settings.read(id), { value: updated })

  // 设置页仍持有旧参数，只改名时须保留另一个窗口刚提交的启动值。
  const renamed = { ...updated, info: { ...updated.info, displayName: 'renamed' } }
  const first = await save(other, initial, draft => { draft.info.displayName = 'renamed' })
  assert.deepEqual(first, { value: { profile: renamed, conflict: false } })
  const baseline = await settings.read(id)
  assert.deepEqual(baseline, { value: renamed })
  const profile = { ...renamed, launch: { ...renamed.launch, migotoEnabled: true, migotoMode: 'dx12' } }
  const saved = await enable(rejected.profile)
  assert.equal(saved.conflict, false)
  assert.equal(saved.profile.info.displayName, 'renamed')
  assert.deepEqual(await settings.read(id), { value: profile })

  // 再反向交错，编辑器只改名称，不能把另一窗口已开启的模式和开关一起回退。
  const latest = { ...profile, info: { ...profile.info, displayName: 'latest' } }
  const second = await save(settings, baseline.value, draft => { draft.info.displayName = 'latest' })
  assert.deepEqual(second, { value: { profile: latest, conflict: false } })
  // 同一字段冲突时，连带提交的其他修改也不能落库。旧草稿无改动时仅刷新快照。
  const conflict = await save(other, renamed, draft => {
    draft.info.displayName = 'conflict'
    draft.launch.args = '--discard'
  })
  assert.deepEqual(conflict, { value: { profile: latest, conflict: true } })
  assert.deepEqual(await save(other, initial), { value: { profile: latest, conflict: false } })
  // 旧页面直接发整份配置也不能绕过基线校验。
  const legacy = await settings.save(id, JSON.stringify(initial))
  assert.ok(legacy.error)
  assert.deepEqual(await settings.read(id), { value: latest })
})
