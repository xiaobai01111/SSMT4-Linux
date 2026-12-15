import { gameRuntimeForm as declaration } from '../../../src/shared/runtimeDeclarations.ts'
import assert from 'node:assert/strict'
import test from 'node:test'
import { runtimeDefaults } from '../../../src/features/games/runtime.ts'
import { matchesRuntime, parseRuntimeForm, runtimeForm, runtimeValue, setRuntimeValue } from '../../../src/features/games/runtimeForm.ts'

// 虚构运行环境只用资源声明接入，键名与现有组件及环境变量无关。
const model = () => ({ ...runtimeDefaults(), sample: { enabled: true, title: 'x', count: 1 } })
const name = { path: 'sample.title', label: 'Name', control: 'text' }

// 保留完整面板结构，让自定义字段和现有字段走同一套表单检查。
function fixture(...fields: unknown[]) {
  return { version: 1, versions: {}, warnings: [], footer: 'Note', panels: [
    { sections: [{ title: 'Sample', fields }] },
  ] }
}

test('读取本次启动的运行环境表单，复用档案中的实际字段和旧偏好', () => {
  assert.deepEqual(runtimeForm.form, declaration)
  const draft = model()
  const when = { 'sample.enabled': true, 'sample.title': { not: 'off' } }
  const form = parseRuntimeForm(fixture(name, { path: 'sample.count', label: 'N', control: 'number', min: 0, step: 1, when },
    { path: 'sample.enabled', label: 'On', control: 'check' }), draft)
  const count = form.panels[0]!.sections[0]!.fields[1]!
  assert.equal(matchesRuntime(draft, count.when), true)
  setRuntimeValue(draft, count.path, 7)
  setRuntimeValue(draft, name.path, 'off')
  assert.equal(matchesRuntime(draft, count.when), false)
  assert.equal(runtimeValue(draft, count.path), 7)
  // 同一份资源声明可在多个游戏之间共享，编辑和重置必须只作用于本次草稿。
  assert.equal(runtimeValue(model(), count.path), 1)
  // 视图中的输入事件不能把数字变成字符串或不可序列化的 NaN。
  assert.throws(() => setRuntimeValue(draft, count.path, '10'))
  assert.throws(() => setRuntimeValue(draft, count.path, Number.NaN))
})

test('校验隐藏控件、重复字段、路径、操作符与标量类型，不向原型写入', () => {
  const defaults = model()
  const invalid = (change: object) => parseRuntimeForm(fixture({ ...name, ...change }), defaults)
  // 资源头、绑定目标和可见条件必须在展示前全部验证。
  assert.throws(() => parseRuntimeForm({ ...fixture(name), version: 2 }, defaults))
  assert.throws(() => parseRuntimeForm(fixture(name, name), defaults))
  // 不能通过构造更深的路径让已有标量变成附带子属性的对象。
  for (const path of ['constructor', '__proto__.text', 'sample', 'sample.title.title', 'sample.missing']) {
    assert.throws(() => invalid({ path }))
    assert.throws(() => setRuntimeValue(defaults, path, 'value'))
  }
  for (const when of [{}, { 'sample.title': 0 }, { 'sample.enabled': { neq: false } }]) assert.throws(() => invalid({ when }))
  for (const control of ['number', 'check', 'unsupported']) assert.throws(() => invalid({ control }))
  assert.throws(() => invalid({ control: 'number', path: 'sample.count', min: 0, step: -1 }))
  assert.throws(() => invalid({ control: 'select', options: [{ value: 'y', label: 'No default' }] }))
})

test('拒绝没有宿主接口、未登记或覆盖默认选项的版本选择器', () => {
  const defaults = model()
  const option = { value: 'x', label: 'Default' }
  const version = (source: string, options: object[]) => ({
    ...fixture({ ...name, control: 'version', source }), versions: { [source]: { manager: 'Manage', options } },
  })
  // 不允许资源把版本查询指向另一类桌面 API，哪怕它有同名方法。
  assert.throws(() => parseRuntimeForm(version('gameProfiles', [option]), defaults))
  // 受管选项的显示名允许相同，底层值必须唯一。
  assert.throws(() => parseRuntimeForm(version('proton', [option, option]), defaults))
  assert.throws(() => parseRuntimeForm(version('proton', [{ ...option, scope: 'any' }]), defaults))
  assert.doesNotThrow(() => parseRuntimeForm(version('proton', [option]), defaults))
})
