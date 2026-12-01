import assert from 'node:assert/strict'
import test from 'node:test'
import { translate } from '../../../locales/translate.mjs'
import { describeInstalledVersion } from '../../../src/features/games/install-version.ts'
import { parseProfile, profileDefaults, profileFilename, profileKey } from '../../../src/features/games/profile.ts'

test('导入草稿可以改名，不改当前游戏的身份，也不沿用其他游戏的默认值', () => {
  const original = profileDefaults('library-a', '甲')
  const imported = parseProfile('{"info":{"configName":"新/名称"},"launch":{"env":[{"key":"TOKEN","value":"a:b"}]}}', original)
  assert.equal(imported.info.displayName, '甲')
  assert.equal(original.info.configName, 'library-a')
  assert.equal(profileFilename(imported.info.configName), '新_名称.json')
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
