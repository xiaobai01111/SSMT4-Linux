import type { RouterConfig } from 'nuxt/schema'
import type { Component } from 'vue'
import { routeDefinitions } from './router'

const views = import.meta.glob<Component>('./views/**/*.vue', { import: 'default' })

const routerOptions = {
  routes: () => routeDefinitions.map(({ name, path, component }) => ({
    name,
    path,
    // 构建时已核对组件路径，这里取出加载函数，页面首次访问时才加载。
    component: views[`./views/${component}`]!,
  })),
} satisfies RouterConfig

// Nuxt Pages 通过默认导出读取路由配置。
//noinspection JSUnusedGlobalSymbols
export default routerOptions
