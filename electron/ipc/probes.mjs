import { dependencySnapshot } from '../../src/shared/systemDependencies.ts'
import { bindNative } from './request.mjs'
import { requestNative } from '../transport/native.mjs'
import { authorizedFrame } from './frame.mjs'
import { operation } from '../transport/log/operation.mjs'

// 探针和降级结果由 Rust 返回，主进程仅为独立诊断分配或复用本窗口的编号。
async function attachDiagnostics(contents, reply) {
  if (!Array.isArray(reply?.selection) || typeof reply.memory !== 'number') throw new Error('原生主机信息回执无效')
  for (const [key, event] of [['native', 'ui-system-info'], ['gl', 'ui-opengl']]) {
    const trace = operation(contents, { module: 'system_info', event, code: 'SYSTEM_PROBE' }, true)
    // 同一故障反复刷新仍复用编号，收到成功帧后恢复独立的诊断通道。
    const issue = reply.probeErrors?.[key]
    if (!issue) await trace.success()
    else {
      if (typeof issue.cause !== 'string' || typeof issue.error !== 'string') throw new Error('系统探测诊断回执无效')
      reply.probeErrors[key] = await trace.failure(new Error(issue.cause), { message: issue.error })
    }
  }
  return reply
}

function dependencyReply(reply) {
  if (!dependencySnapshot(reply)) throw new Error('系统依赖探测回执无效')
  return reply
}

export function bindSystemInfo(contents, page, root) {
  // 探测没有请求正文。并发页面刷新共享一次读操作，不能合并两个探针的诊断。
  const probe = { root, share: true, module: 'system_info', code: 'SYSTEM_PROBE', polling: true }
  // 总传输预算覆盖两条并行图形探测的最长超时和宿主回收。
  bindNative(contents, page, {
    ...probe, channel: 'ssmt4:system-info', command: ['ui-host-info', 'desktop'], event: 'ui-host-info',
    options: { timeout: 18000, maxBuffer: 2 * 1024 * 1024, killSignal: 'SIGKILL' },
    reply: reply => attachDiagnostics(contents, reply),
  })
  // 依赖服务不可达时必须返回空值，不能错误报告所有依赖均已缺失。
  bindNative(contents, page, {
    ...probe, channel: 'ssmt4:system-dependencies', command: ['ui-system-dependencies', 'desktop'], event: 'ui-system-dependencies',
    options: { timeout: 11000, maxBuffer: 4096, killSignal: 'SIGKILL' },
    reply: dependencyReply, onFailure: () => null,
  })
}

// 只有开发窗口获得这两个固定端口；完成回执必须明确表示已提交。
export function bindOnboarding(contents, page, { root, quit }) {
  for (const complete of [false, true]) {
    bindNative(contents, page, {
      root, channel: complete ? 'ssmt4:onboarding-complete' : 'ssmt4:onboarding',
      command: complete ? ['ui-onboarding', 'complete'] : ['ui-onboarding'],
      module: 'onboarding', event: complete ? 'complete' : 'read', polling: !complete,
      options: { timeout: 5000, maxBuffer: 4096 },
      code: complete ? 'ONBOARDING_COMPLETE' : 'ONBOARDING_READ',
      failure: complete ? 'ONBOARDING_COMPLETE_FAILED' : 'ONBOARDING_READ_FAILED',
      reply({ status, version }) {
        const valid = status === 'completed' || (!complete && status === 'started')
        if (!valid || typeof version !== 'string' || !version.trim()) throw new Error('初始化状态回执无效')
        return { status, version }
      },
    })
  }
  contents.ipc.on('ssmt4:onboarding-decline', event => {
    if (authorizedFrame(contents, page, event)) quit()
  })
}

// 启动握手专用，不能通过页面发起。
export async function prepareMinidump(root) {
  const reply = await requestNative(root, ['ui-minidump'], { timeout: 5000, maxBuffer: 65536 })
  return reply?.path
}
