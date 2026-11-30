const blockedKeys = new Set(['__proto__', 'prototype', 'constructor'])

function plainObject(value) {
  return value != null && Object.getPrototypeOf(value) === Object.prototype
}

function validContainer(value) {
  // 稀疏数组即使只有一个自有键，序列化时也会按 length 展开。
  return Array.isArray(value) ? value.length <= 128 : plainObject(value)
}

// 在序列化前限制嵌套、条目、字符串和总预算，恶意对象不能靠深层数组占满主线程。
export function boundedObject(value, budget = 16384) {
  if (!plainObject(value)) return false
  let nodes = 0
  function visitFields(item, depth) {
    for (const key in item) {
      // 拒绝构造器属性和原型键，防止配置随后合并进普通对象时引入副作用。
      if (!Object.hasOwn(item, key) || blockedKeys.has(key)) return false
      budget -= key.length + 4
      if (!visit(item[key], depth + 1)) return false
    }
    return true
  }
  function visit(item, depth) {
    if (++nodes > 1024 || depth > 8 || budget < 0) return false
    if (typeof item === 'string') return (budget -= item.length) >= 0
    if (item === null || typeof item === 'boolean' || Number.isFinite(item)) return true
    return validContainer(item) && visitFields(item, depth)
  }
  return visit(value, 0)
}

// 额度属于单个窗口的入口；批量事件按条数而不是 IPC 次数扣减。
export function rateLimit(capacity) {
  let tokens = capacity, last = performance.now()
  return (cost = 1) => {
    const now = performance.now()
    tokens = Math.min(capacity, tokens + (now - last) * capacity / 1000)
    last = now
    if (cost > tokens) return false
    tokens -= cost
    return true
  }
}
