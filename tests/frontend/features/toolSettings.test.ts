import assert from 'node:assert/strict'
import test from 'node:test'
import { managedTool, toolCatalog, toolDefaults } from '../../../src/features/mods/toolPreview.ts'
import { runtimeField } from '../../../src/shared/runtimeResource.ts'

// 将测试工具接到两个虚构的加载器协议，验证表单无须识别工具或游戏名称。
const level = {
  key: 'level', type: 'select', label: 'Level', default: 1,
  options: [{ id: 'zero', value: 0, label: 'Off' }, { id: 'one', value: 1, label: 'One' }],
}
const sample = {
  protocols: ['example', 'another'], managedBy: 'info.external',
  fields: [level, { key: 'enabled', type: 'toggle', label: 'Enabled', default: true }],
  preview: [{ section: 'Options', key: 'Enabled', field: 'enabled', values: { true: '1', false: '0' } }],
}

test('使用同一张表的加载器独立保存草稿，显式关闭和零都优先于默认值', () => {
  const catalog = toolCatalog([sample])
  const spec = catalog.get('example')!
  assert.equal(spec, catalog.get('another'))
  // 修改本地草稿不应污染上次保存的记录，之后创建新配置仍使用资源默认值。
  const saved = { level: 0, enabled: false }
  const draft = toolDefaults(spec, saved)
  assert.deepEqual(draft, saved)
  draft.enabled = true
  assert.equal(saved.enabled, false)
  assert.deepEqual(toolDefaults(spec), { level: 1, enabled: true })
})

test('版本号和受管工具检查只读取快照的自有属性', () => {
  const spec = toolCatalog([sample]).get('example')!
  // 受管标志和版本来自同一路径的不同层，缺失父级时不能继续读取。
  const data = { info: { external: { version: '2' } } }
  assert.equal(runtimeField(data, 'info.external.version'), '2')
  assert.equal(managedTool(spec, data), true)
  // 继承的属性不能触发托管模式，原型自带的构造器也不能用于显示版本。
  assert.equal(managedTool(spec, Object.create(data)), false)
  assert.equal(managedTool(spec, { info: null }), false)
  assert.equal(runtimeField(data, 'info.constructor.name'), undefined)
})

test('表单拒绝重复声明、未登记字段和有歧义的默认选项', () => {
  // 一个协议只对应一张表，单张表中同名字段也不能彼此覆盖。
  assert.throws(() => toolCatalog([sample, sample]))
  assert.throws(() => toolCatalog([{ ...sample, fields: [...sample.fields, level] }]))
  // 预览只能引用同一表单的字段及普通键名。
  for (const row of [{ field: 'missing' }, { key: '__proto__' }, { section: 'Extra\nRow' }]) {
    assert.throws(() => toolCatalog([{ ...sample, preview: [{ ...sample.preview[0], ...row }] }]))
  }
  // 枚举保存底层数值，不能用外观相同的字符串代替。
  for (const patch of [{ default: '1' }, { options: [] }, { options: [...level.options, level.options[0]] }]) {
    assert.throws(() => toolCatalog([{ ...sample, fields: [{ ...level, ...patch }], preview: [] }]))
  }
})
