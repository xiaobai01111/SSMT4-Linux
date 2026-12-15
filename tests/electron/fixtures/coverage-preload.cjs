const { EventEmitter } = require('node:events')
const { createRequire, registerHooks } = require('node:module')
const { fileURLToPath } = require('node:url')

let renderer, globals
exports.contextBridge = { exposeInMainWorld: (key, value) => { globals[key] = value } }
Object.defineProperty(exports, 'ipcRenderer', { get: () => renderer })

exports.loadPreload = (entry, flags = [], sandboxed) => {
  globals = {}
  const sent = []
  // 只替换 Electron 的边界。入口仍用标准加载器执行，IPC 收发与事件订阅相互独立。
  renderer = new EventEmitter()
  renderer.invoke = async (channel, ...args) => ({ channel, args })
  renderer.send = (...args) => sent.push(args)
  const load = createRequire(entry)
  const file = load.resolve(fileURLToPath(entry))
  // 只重定向 Electron，CommonJS 默认解析器接收绝对文件路径而不是 file: URL。
  const hook = registerHooks({ resolve(name, context, next) {
    return next(name === 'electron' ? __filename : name, context)
  } })
  // 桌面进程把只读启动标记写入 argv；每次装载后恢复 Node 进程原有标记。
  const { argv, sandboxed: original } = process
  process.argv = [...argv.slice(0, 2), ...flags]
  process.sandboxed = sandboxed
  try {
    // 同一实际文件可按不同启动参数重载，V8 仍把覆盖率记到生产入口。
    delete load.cache[file]
    load(file)
    return { ...globals, renderer, sent }
  } finally {
    process.argv = argv
    if (original === undefined) delete process.sandboxed
    else process.sandboxed = original
    hook.deregister()
  }
}
