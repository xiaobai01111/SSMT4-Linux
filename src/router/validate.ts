import { hasMessage } from '../../locales/translate.mjs'

/** 路由表允许附加标量字段，任何字段中的嵌套对象或数组都会使记录无效。 */
function isFlatRecord(value: unknown): value is Record<string, unknown> {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) {
    return false
  }
  return Object.values(value).every(field => field === null || typeof field !== 'object')
}

/** 名称的空白检查只用于判断有效性，注册和查重都使用配置中的原值。 */
function readRouteFields(value: unknown, entry: string) {
  if (!isFlatRecord(value)) {
    throw new Error(`${entry} 必须是扁平对象，字段值不能是对象或数组`)
  }
  const { name, path, component, navKey } = value
  if (typeof name !== 'string' || !name.trim() || typeof path !== 'string' || !path.startsWith('/')) {
    throw new Error(`${entry} 需要非空的 name 和以 / 开头的 path`)
  }
  return { name, path, component, navKey }
}

/** views 中的路径相对于 src/views，与运行时加载组件使用的路径一致。 */
export function validateRoutes(routes: unknown, views: ReadonlySet<string>) {
  if (!Array.isArray(routes)) {
    throw new Error('router.json 的顶层必须是路由数组')
  }

  const names = new Set<string>()
  const paths = new Set<string>()
  for (const [index, value] of routes.entries()) {
    const entry = `router.json 第 ${index + 1} 条路由`
    const { name, path, component, navKey } = readRouteFields(value, entry)
    // name 用于按名跳转，path 用于匹配 URL，任一重复都会让路由指向产生歧义。
    if (names.has(name) || paths.has(path)) {
      throw new Error(`${entry} 的名称或路径重复（${name}，${path}）`)
    }
    if (typeof component !== 'string' || !views.has(component)) {
      throw new Error(`${entry} 的 component 在 src/views/ 下找不到：${component}`)
    }
    if (navKey !== undefined && (typeof navKey !== 'string' || !hasMessage(navKey))) {
      throw new Error(`${entry} 的 navKey 必须是已登记的语言键`)
    }
    names.add(name)
    paths.add(path)
  }
}
