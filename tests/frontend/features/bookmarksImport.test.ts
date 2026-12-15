import assert from 'node:assert/strict'
import { isBuiltin, registerHooks } from 'node:module'
import test from 'node:test'

// 单独运行这个测试文件，避免主进程测试预载的模块绕过解析钩子。
test('常用网址页的收藏模块可在没有 Node 内置模块时加载', async t => {
  // 开发模式逐个加载依赖，即使页面没有调用主进程函数也会解析它的导入。
  const hooks = registerHooks({ resolve(name, context, next) {
    assert.ok(!isBuiltin(name), `收藏模块导入了 ${name}`)
    return next(name, context)
  } })
  t.after(() => hooks.deregister())
  await import('../../../src/features/storage/bookmarks.ts')
})
