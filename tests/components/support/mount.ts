import { ElMessage, ElNotification } from 'element-plus'
import { createPinia, disposePinia } from 'pinia'
import { expect, onTestFinished, vi } from 'vitest'
import * as vue from 'vue'
import { createMemoryHistory, createRouter, RouterLink, RouterView, useRoute, useRouter } from 'vue-router'
import { routeDefinitions } from '@/router'

// Nuxt 自动导入的应用函数仍调用真实实现，不替换页面、仓库或业务状态。
const modules = import.meta.glob<Record<string, unknown>>('../../../src/{composables,stores}/**/*.ts', { eager: true })
const autoImports = Object.fromEntries(Object.values(modules).flatMap(module => Object.entries(module))
  .filter(([name, value]) => name.startsWith('use') && typeof value === 'function'))
const views = import.meta.glob<vue.Component>('../../../src/views/*.vue', { import: 'default' })
const { computed, defineAsyncComponent, getCurrentScope, nextTick, onBeforeMount, onBeforeUnmount, onMounted, onScopeDispose,
  onUnmounted, reactive, ref, shallowReactive, shallowRef, toRef, toValue, useId, useTemplateRef, watch, watchEffect } = vue

interface MountOptions {
  props?: Record<string, unknown>
  globals?: Record<string, unknown>
  path?: string
}

function useHead(read: () => { title?: string }) {
  const previous = document.title
  // 标题随页面生命周期变化，卸载后不能影响下一个用例。
  watchEffect(() => { document.title = read().title ?? previous })
  onScopeDispose(() => { document.title = previous })
}

function createState() {
  const values = new Map<string, vue.Ref>()
  return <T>(key: string, initial: () => T) => {
    // 同一窗口共享 Nuxt 的命名状态；不同挂载各自持有一份。
    if (!values.has(key)) values.set(key, ref(initial()))
    return values.get(key) as vue.Ref<T>
  }
}

export async function mountSurface(component: vue.Component, options: MountOptions = {}) {
  const pinia = createPinia()
  // 路由保留生产名称与组件映射，测试链接和路由监听看到的是同一条记录。
  const router = createRouter({ history: createMemoryHistory(), routes: routeDefinitions.map(route => ({
    name: route.name, path: route.path, component: views[`../../../src/views/${route.component}`],
  })) })
  const context = {
    ...autoImports, computed, defineAsyncComponent, getCurrentScope, nextTick, onBeforeMount, onBeforeUnmount, onMounted, onScopeDispose,
    onUnmounted, reactive, ref, shallowReactive, shallowRef, toRef, toValue, useId, useTemplateRef, watch, watchEffect,
    useHead, useRoute, useRouter, useState: createState(),
    // 静态桌面与网页构建使用同一相对资源前缀；媒体加载仍交给 DOM。
    useRuntimeConfig: () => ({ app: { baseURL: '/', cdnURL: './' } }),
    ...options.globals,
  }
  for (const [name, value] of Object.entries(context)) vi.stubGlobal(name, value)
  // 挂到文档中，让原生对话框、表单和组件通知共享同一焦点环境。
  const root = document.body.appendChild(document.createElement('div'))
  const app = vue.createApp(() => vue.h(component, options.props)).use(pinia)
  app.component('NuxtLink', RouterLink).component('NuxtPage', RouterView).component('NuxtRouteAnnouncer', () => null)
  let mounted = false
  onTestFinished(async () => {
    // 先结束组件副作用，再撤销桥接对象；卸载本身仍可能读取浏览器事件。
    if (mounted) app.unmount()
    disposePinia(pinia)
    document.body.removeChild(root)
    // 非作用域通知挂在根节点外，必须等退场完成才能交给下一用例。
    vi.useRealTimers()
    ElNotification.closeAll()
    ElMessage.closeAll()
    try {
      await vi.waitFor(() => expect(document.querySelector('.el-notification.app-feedback, .el-message.app-feedback')).toBeNull())
    } finally {
      vi.restoreAllMocks()
      vi.unstubAllGlobals()
    }
  })
  // 先定位深链接，避免页面收到初始化的空 query 后请求错误的宿主资源。
  await router.push(options.path ?? '/')
  app.use(router).mount(root)
  mounted = true
  return { root, app, pinia, router }
}
