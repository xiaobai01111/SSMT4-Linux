// 桌面使用本次启动随包资源的只读快照。浏览器预览和独立工具直接消费资源仓文件。
type Resources = Record<string, unknown>
type RuntimeWindow = typeof globalThis & { ssmt4Desktop?: { runtimeDeclarations?: () => Resources, runtimeSnapshot?: () => unknown } }
let declarations: Resources | undefined

// 资源只可指定快照的自有字段路径。路径中任一层缺失即停止，不能沿原型链读取值。
export function runtimeField(value: unknown, path: string) {
  for (const key of path.split('.')) {
    if (!value || typeof value !== 'object' || !Object.hasOwn(value, key)) return
    value = (value as Record<string, unknown>)[key]
  }
  return value
}

export function runtimeResource<T>(name: string, bundled: T): T {
  const desktop = (globalThis as RuntimeWindow).ssmt4Desktop
  // 新桥的声明已经在 runtimeConfig 中按窗口缓存，避免再读旧形状的同步 IPC。
  if (desktop?.runtimeSnapshot) return structuredClone(bundled)
  const read = desktop?.runtimeDeclarations
  if (!read) return bundled
  declarations ??= read()
  if (!declarations || !Object.hasOwn(declarations, name) || typeof declarations[name] !== 'object' || !declarations[name]) {
    throw new Error(`运行资源快照缺少模块 ${name}，请恢复资源`)
  }
  // 桥接快照不可变，编辑草稿时仅使用本地的数据副本。
  return structuredClone(declarations[name]) as T
}
