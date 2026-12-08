// 草稿按现有版本白名单投影，不走会填充默认值的界面读取路径。
export function browserDraftRecords(runtime, { object, invalid, sensitive, credentialKey, credentialUrl, same }) {
  // 结构样例只验证已有字段的形状，不用来补齐部分旧草稿。
  const shape = {
    info: { configName: '', displayName: '', icon: '', cover: '', backgroundType: '', image: '', video: '', fit: '', loop: true, muted: true },
    launch: { executable: '', args: '', cwd: '', preScript: '', postScript: '', prefix: '', systemPicker: true, migotoEnabled: false, migotoMode: 'dx11', env: [] },
    runtime,
  }

  // 识别具名参数与变量赋值，不把普通命令文本当作通用密钥库。
  function privateCommand(text) {
    return (text.match(/[^\s]+/g) ?? []).some(token => {
      const part = token.replace(/^['"]+|['"]+$/g, '')
      const name = part.split(/[=:]/, 1)[0]
      return (part.startsWith('-') || /[=:]/.test(part)) && credentialKey(name)
    })
  }

  function environmentRow(input) {
    // 环境变量保留名称和值的配对，不能把形状异常的旧条目混入可信对象。
    const row = object(input)
    if (Object.keys(row).length !== 2 || typeof row.key !== 'string' || typeof row.value !== 'string') throw invalid()
    return { key: row.key, value: row.value }
  }

  function environment(input, roles) {
    if (!Array.isArray(input)) throw invalid()
    const safe = [], hidden = []
    for (const inputRow of input) {
      const row = environmentRow(inputRow)
      const target = credentialKey(row.key) || credentialUrl(row.value) ? hidden : safe
      target.push(row)
    }
    if (hidden.length) roles.add('environment')
    // 显式空列表与含有秘密但没有可归档项的列表含义不同。
    return { safe: hidden.length && !safe.length ? undefined : safe, hidden: hidden.length ? hidden : undefined }
  }

  function isCommand(scope, key) {
    return scope === 'launch' && ['args', 'preScript', 'postScript'].includes(key)
  }

  function credentialRole(text, command) {
    if (credentialUrl(text)) return command ? 'arguments' : 'fields'
    if (command && privateCommand(text)) return 'arguments'
  }

  function scalar(value, { example, command }, roles) {
    if (typeof value !== typeof example) throw invalid()
    if (typeof value === 'number' && (!Number.isFinite(value) || value < 0)) throw invalid()
    const role = typeof value === 'string' ? credentialRole(value, command) : undefined
    if (!role) return { safe: value }
    // 只将角色上报，带凭据的原值仅用于保持当前现场。
    roles.add(role)
    return { hidden: value }
  }

  function field(value, { example, key, scope }, roles) {
    if (Array.isArray(example)) return environment(value, roles)
    if (typeof example === 'object') return fields(value, example, { roles, scope: key })
    return scalar(value, { example, command: isCommand(scope, key) }, roles)
  }

  function fields(input, model, { roles, scope }) {
    // 未知字段不能猜测新版本的含义，整项报告不可读。
    const safe = {}, hidden = {}
    for (const [key, value] of Object.entries(object(input))) {
      if (!Object.hasOwn(model, key)) throw invalid()
      const projected = field(value, { example: model[key], key, scope }, roles)
      if (projected.safe !== undefined) safe[key] = projected.safe
      if (projected.hidden !== undefined) hidden[key] = projected.hidden
    }
    return { safe, hidden: Object.keys(hidden).length ? hidden : undefined }
  }

  function validateImageInfo(info) {
    if (info?.backgroundType !== undefined && !['image', 'video'].includes(info.backgroundType)) throw invalid()
    if (info?.fit !== undefined && !['cover', 'contain', 'fill'].includes(info.fit)) throw invalid()
  }

  function draft(text) {
    const input = object(JSON.parse(text))
    validateImageInfo(input.info)
    const mode = input.launch?.migotoMode
    if (mode !== undefined && !['dx11', 'dx12', 'zzmidx12', 'wwmi-dx12'].includes(mode)) throw invalid()
    const roles = new Set()
    const { safe, hidden } = fields(input, shape, { roles })
    const value = { formatVersion: 1, draft: safe }
    if (roles.size) value.needsConfiguration = [...roles].sort()
    return { value, hidden: hidden ?? {} }
  }

  // 合并只保留当前现场的秘密；可信副本不能提供秘密或清空它们。
  function addPrivate(target, hidden) {
    for (const [key, value] of Object.entries(hidden)) {
      if (Array.isArray(value)) target[key] = [...(target[key] ?? []), ...value]
      else if (typeof value === 'object') addPrivate(target[key] ??= {}, value)
      else target[key] = value
    }
    return target
  }

  function encodeDraft(after, raw) {
    const hidden = raw === null ? {} : draft(raw).hidden
    if (after === null) {
      // 无法只删除可归档字段来实现整个草稿的删除语义。
      if (Object.keys(hidden).length) throw sensitive()
      return null
    }
    const encoded = JSON.stringify(addPrivate(structuredClone(after.draft), hidden))
    // 合并后按正常读取重新投影，确认现场秘密不改变可信的公开值。
    if (!same(draft(encoded).value, after)) throw sensitive()
    return encoded
  }

  return { draft, encodeDraft }
}
