import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { stripTypeScriptTypes } from 'node:module'
import vm from 'node:vm'
import { messagesFor } from '../../../src/shared/translate.ts'
import { windowScripts } from '../../../scripts/build/windowScripts.ts'

// 独立日志窗口使用最小 DOM 和桥接替身；事件由实际查看器脚本注册。
export function createHarness({ language = 'zh-CN', pages = [], history = {} } = {}) {
  class ElementStub {
    constructor(tag) {
      this.tagName = tag.toUpperCase()
      this.children = []
      this.dataset = {}
      this.attributes = new Map()
      this.listeners = new Map()
      this.className = ''
      this.value = ''
      // 交互状态由脚本控制；替身不负责自动重置输入。
      this.placeholder = ''
      this.disabled = false
      this.scrollTop = 0
      this.scrollHeight = 100
      this.clientHeight = 100
      this._textContent = ''
      this.classList = {
        // 保留更改前的类名，使等级和过滤样式能同时存在。
        toggle: (name, force) => {
          const set = new Set(this.className.split(/\s+/).filter(Boolean))
          const enable = force === undefined ? !set.has(name) : Boolean(force)
          if (enable) set.add(name)
          this.className = [...set].filter(item => enable || item !== name).join(' ')
          return enable
        },
        contains: name => this.className.split(/\s+/).filter(Boolean).includes(name),
      }
    }
    // 只模拟脚本使用的浏览器语义，不把界面判断移进替身。
    get childElementCount() { return this.children.length }
    get firstElementChild() { return this.children[0] ?? null }
    get textContent() {
      return this.children.length ? this.children.map(c => c.textContent).join('') : this._textContent
    }
    // 类似 DOM 的 textContent 赋值会替换所有子节点。
    set textContent(v) {
      this.children = []
      this._textContent = String(v ?? '')
    }
    append(...nodes) {
      // DocumentFragment 在 DOM 中会展开成子节点，而非留在列表里。
      for (const node of nodes) {
        if (node?.children && node.tagName === 'FRAGMENT') this.children.push(...node.children)
        else this.children.push(typeof node === 'string' ? { textContent: node, children: [] } : node)
      }
    }
    removeChild(node) {
      // 删除不是幂等操作，错误的节点引用应像真实 DOM 一样失败。
      const idx = this.children.indexOf(node)
      assert.ok(idx >= 0, '删除的节点必须属于这一列表')
      this.children.splice(idx, 1)
    }
    replaceChildren(...nodes) {
      this.children = []
      this.append(...nodes)
    }
    getAttribute(name) { return this.attributes.get(name) ?? null }
    setAttribute(name, value) { this.attributes.set(name, String(value)) }
    addEventListener(type, fn) {
      const list = this.listeners.get(type) ?? []
      list.push(fn)
      this.listeners.set(type, list)
    }
    // 仍由查看器自己的监听器推进状态变化。
    dispatch(type) {
      for (const fn of this.listeners.get(type) ?? []) fn({ target: this })
    }
  }

  function elementFromMarkup(tag, attributes) {
    const element = new ElementStub(tag)
    element.className = attributes.match(/\sclass="([^"]+)"/)?.[1] ?? ''
    // 不把默认禁用和隐藏交给脚本猜测；首次交互前由原始标记决定。
    element.hidden = /(?:^|\s)hidden(?:\s|$)/.test(attributes)
    element.disabled = /(?:^|\s)disabled(?:\s|$)/.test(attributes)
    const pressed = attributes.match(/\saria-pressed="([^"]+)"/)?.[1]
    if (pressed) element.setAttribute('aria-pressed', pressed)
    return element
  }

  // 从实际标记取 ID 和初始状态，替身不会掩盖控件缺失或初始面板错误。
  const viewerPage = new URL('../../../src/windows/logViewer/index.html', import.meta.url)
  const markup = readFileSync(viewerPage, 'utf8')
  const elements = new Map()
  const labelElements = []
  for (const [, tag, attributes] of markup.matchAll(/<([a-z][\w-]*)(\s[^<>]*)>/g)) {
    const id = attributes.match(/\sid="([^"]+)"/)?.[1]
    const label = attributes.match(/\sdata-i18n="([^"]+)"/)?.[1]
    if (!id && !label) continue
    const element = elementFromMarkup(tag, attributes)
    if (id) elements.set(id, element)
    if (label) {
      element.dataset.i18n = label
      labelElements.push(element)
    }
  }
  // 生命周期事件独立于元素事件，关闭窗口时不必运行下一轮分页。
  const windowListeners = new Map()
  const document = {
    documentElement: new ElementStub('html'),
    title: '',
    getElementById: id => elements.get(id) ?? null,
    querySelector: () => null,
    querySelectorAll: selector => {
      assert.equal(selector, '[data-i18n]')
      return labelElements
    },
    createElement: tag => new ElementStub(tag),
    createDocumentFragment: () => new ElementStub('fragment'),
  }
  const queue = [...pages]
  const windowObj = {
    // 每页原样送入脚本，空回包与拒绝分别模拟两类连接状态。
    ssmt4LiveLogs: {
      language,
      messages: messagesFor(language, 'logViewer.'),
      page: async () => {
        // 预置页耗尽后模拟空闲写者，不把队列末尾误当成连接断开。
        const reply = queue.length ? queue.shift() : { events: [], skipped: 0 }
        if (reply instanceof Error) throw reply
        return reply
      },
      logFiles: async () => [],
      ...history,
    },
    addEventListener: (type, fn) => {
      const list = windowListeners.get(type) ?? []
      list.push(fn)
      windowListeners.set(type, list)
    },
  }
  // 按真实 defer 脚本顺序执行；各脚本的经典顶层词法作用域保持共享。
  const scripts = markup.matchAll(/<script src="([^"]+)" defer><\/script>/g)
  // 轮询只能由本测试推进，不依赖真实延时，也不留下后台定时器。
  const timers = new Map()
  let nextTimer = 0
  const context = {
    window: windowObj,
    document,
    setTimeout: callback => { timers.set(++nextTimer, callback); return nextTimer },
    clearTimeout: timer => timers.delete(timer),
  }
  // 运行公共通知脚本，只替换外部渲染器；重试测试调用它生成的真实操作。
  const notices = []
  const Vue = {
    h: (tag, props, children) => ({ tag, props, children: children ?? props }),
    ref: value => ({ value }),
  }
  const ElementPlus = { ElNotification(options) {
    // 退出按钮和程序关闭都经由 Element Plus 的同一个回调清理。
    const dismiss = () => {
      if (notice.closed) return
      notice.closed = true
      options.onClose({})
    }
    const view = () => typeof options.message === 'function' ? options.message() : undefined
    const notice = {
      type: options.type, duration: options.duration, appendTo: options.appendTo, closed: false, dismiss,
      get text() { return view()?.children[0].children ?? options.message },
      get action() { return view()?.children[1] },
    }
    notices.push(notice)
    return { close: dismiss }
  } }
  function runViewerScript(name) {
    if (name.endsWith('/vue.runtime.global.prod.js')) context.Vue = Vue
    else if (name.endsWith('/index.full.min.js')) context.ElementPlus = ElementPlus
    else {
      // 直接测试最新源码，保留行号，避免未重新生成的文件影响行为或覆盖率。
      const script = name.replace('../../../.nuxt/windows/', '')
      const source = new URL('../../../src/' + windowScripts[script], import.meta.url)
      vm.runInContext(stripTypeScriptTypes(readFileSync(source, 'utf8')), context, { filename: source.pathname })
    }
  }
  vm.createContext(context)
  for (const [, name] of scripts) runViewerScript(name)
  return {
    element: id => elements.get(id), document, windowListeners, timers, notices,
    // 查看器没有原生对话框，测试可用同一公共通知入口接入对话框夹具。
    showNotice: entry => context.ssmt4Notify.show(ElementPlus.ElNotification, Vue, entry),
    async advance() {
      const next = timers.entries().next().value
      assert.ok(next, '查看器没有预约下一次轮询')
      const [id, callback] = next
      const fired = timers.delete(id)
      assert.ok(fired, '同一个定时器只能触发一次')
      // 回调可能在等待 IPC 回执；下一轮由它完成后重新计划。
      await callback()
    },
  }
}
