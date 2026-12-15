import assert from 'node:assert/strict'
import { registerHooks } from 'node:module'
import test from 'node:test'
import { createPinia } from 'pinia'
import { ref } from 'vue'
import { resourceRows } from '../../../src/components/settings/maintenance/resourceRows.ts'

test('展示宿主逐项状态，受总索引限制的项即使完成核验也不标为已同步', () => {
  // 保留大整数与点分版本的原始文本，不按数字大小重新判断能否更新。
  const report = { local: { resource: '3', legacy: '1.0.0', minor: '1.9.99', patch: '1.0.10', precise: '1.0.9007199254740993', equal: '2.1.0' } }
  const preview = { remote: { resource: '3', legacy: '9223372036854775807', minor: '1.10.0', patch: '1.0.2', precise: '1.0.9007199254740992', equal: '2.1.0' },
    statuses: { resource: 'synced', legacy: 'localNewer', minor: 'indexBlocked', patch: 'localNewer', precise: 'localNewer', equal: 'synced' } }
  // 进度只说明这一项处理完毕，不能越过总索引显式发布较新版本。
  const rows = resourceRows(report, preview, new Map([['minor', '1.9.99']]))
  const statuses = rows.map(({ name, status }) => [name, status])
  assert.deepEqual(statuses, [
    ['resource', 'synced'], ['equal', 'synced'], ['legacy', 'localNewer'],
    ['minor', 'indexBlocked'], ['patch', 'localNewer'], ['precise', 'localNewer'],
  ])
  assert.equal(rows.find(row => row.name === 'precise').local, '1.0.9007199254740993')
})

test('游戏版本来自固定提交，显示待同步和逐项完成后的本地版本', () => {
  const report = { localGames: { 示例: '1.0.3', 已核验: '1.0.10' } }
  const name = 'Game/示例'
  const preview = { remote: { [name]: '1.0.0', 'Game/已核验': '1.0.0' }, statuses: { [name]: 'pending', 'Game/已核验': 'synced' } }
  const completed = new Map()
  // 清单版本可以是点分文本，界面仍以整包摘要决定同步状态。
  const row = folder => resourceRows(report, preview, completed).find(item => item.name === folder)
  assert.deepEqual(row(name), { name, local: '1.0.3', remote: '1.0.0', status: 'pending' })
  // 最终快照返回前，已完成行应立即显示刚交付的版本。
  completed.set(name, null)
  assert.deepEqual(row(name), { name, local: '1.0.0', remote: '1.0.0', status: 'synced' })
  // 已核验的游戏不会因普通版本排序或无版本的完成事件显示成被降级。
  completed.set('Game/已核验', null)
  assert.deepEqual(row('Game/已核验'), { name: 'Game/已核验', local: '1.0.10', remote: '1.0.0', status: 'synced' })
})

test('资源操作在本页或离页均只通知一次，读取故障可单独恢复', async t => {
  // 仅在加载 Pinia store 时接管 Nuxt 别名与通知出口，避免影响之后的模块加载。
  const hooks = registerHooks({ resolve(name, context, next) {
    if (name === '@/composables/useUiText') return { url: 'data:text/javascript,' + encodeURIComponent(`import { translate } from ${JSON.stringify(new URL('../../../src/shared/translate.ts', import.meta.url).href)}; export const useUiText = () => (key, params) => translate('zh-CN', key, params)`), shortCircuit: true }
    if (name === '@/features/feedback/notifications') return { url: 'data:text/javascript,export const showNotification = (...args) => window.notices.push(args)', shortCircuit: true }
    if (name.startsWith('@/')) return next(new URL('../../../src/' + name.slice(2) + '.ts', import.meta.url).href, context)
    return next(name, context)
  } })
  const { useResourceCheckStore } = await import('../../../src/stores/resourceCheck.ts').finally(() => hooks.deregister())
  const operationId = '1a785a01-0123-4abc-8def-000000000001'
  const report = { sources: [], configuration: '', preview: null, local: { resource: '1.0.0' } }
  const diagnostics = []
  let unavailable = true
  // 两种路由各覆盖一条故障路径，不依赖故障发生时面板是否还挂载。
  const route = { name: 'settings', query: { section: 'resource-check' } }
  globalThis.useState = (_, init) => ref(init())
  globalThis.useRouter = () => ({ currentRoute: ref(route) })
  globalThis.window = {
    notices: [],
    ssmt4Logging: { write: async event => { diagnostics.push(event) } },
    ssmt4Desktop: {
      async resourceCheck(action) {
        // 覆盖有故障回执和没有回执的传输中断，再恢复读取与资源传输。
        if (unavailable) {
          if (action === 'restore') throw new Error('传输中断')
          return action === 'read' ? { ...report, error: 'unknown I/O fault: /raw/path $&', operationId }
            : { ...report, error: 'resource operation unsuccessful', errorCode: 'RESOURCE_OPERATION_FAILED', operationId }
        }
        if (action === 'check') return { ...report, preview: { available: true } }
        return { ...report, restartRequired: action === 'apply', changed: action === 'apply' || action === 'restore' }
      },
      // 用例不发送进度事件，但 apply 仍需获得可退订的桥接句柄。
      onResourceProgress: () => () => {},
    },
  }
  t.after(() => { delete globalThis.window; delete globalThis.useState; delete globalThis.useRouter })
  const store = useResourceCheckStore(createPinia())
  await store.run('apply')
  // 失败回执保留局部状态和原宿主编号，但不重复写入内联提示。
  assert.deepEqual(store.state.local, report.local)
  assert.deepEqual(window.notices[0], ['error', '更新资源', `资源操作失败。 [诊断 ${operationId}]`])
  assert.equal(store.readFailure, '')
  assert.deepEqual(diagnostics, [])
  route.query.section = 'appearance'
  await store.run('restore')
  assert.equal(diagnostics.length, 1)
  assert.equal(diagnostics[0].event, 'resources_check')
  assert.equal(store.readFailure, '')
  assert.deepEqual(window.notices, [
    ['error', '更新资源', `资源操作失败。 [诊断 ${operationId}]`],
    ['warning', '全量拉取资源', `无法确认资源操作结果。 [诊断 ${diagnostics[0].operationId}]`],
  ])
  // 读取故障留给资源面板显示，恢复后只清除读取状态，不另发操作通知。
  await store.run('read')
  assert.equal(store.readFailure, `unknown I/O fault: /raw/path $& [诊断 ${operationId}]`)
  assert.equal(window.notices.length, 2)
  unavailable = false
  await store.run('read')
  assert.equal(store.readFailure, '')
  assert.equal(window.notices.length, 2)
  await store.run('restore')
  route.query.section = 'resource-check'
  await store.run('check')
  await store.run('apply')
  assert.deepEqual(window.notices.slice(2), [
    ['success', '全量拉取资源', '资源已更新。'],
    ['info', '资源检测', '检测到资源更新。'],
    ['success', '更新资源', '资源已更新。请完全退出并重新打开启动器，使新的运行配置生效。'],
  ])
})
