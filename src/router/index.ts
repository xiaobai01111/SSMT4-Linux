import { config } from '../shared/toml.ts'

export { validateRoutes } from './validate.ts'

/** component 相对于 src/views，静态路由可用 navKey 指定导航文案键。 */
interface RouteDefinition {
  name: string
  path: string
  component: string
  navKey?: string
}

/** 路由注册和导航菜单共用构建时校验过的路由表，导航项按表中的顺序排列。 */
export const routeDefinitions: readonly RouteDefinition[] = config<{ routes: RouteDefinition[] }>('src/assets/router/router.toml').routes
