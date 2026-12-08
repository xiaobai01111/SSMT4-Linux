import { readFileSync, writeFileSync, writeSync } from 'node:fs'
import { constants } from 'node:os'
import { join } from 'node:path'
import { LaunchError } from './environment.mjs'
import { gameFiles, planGame, runGame, runPayload } from './execute.mjs'
import { launchValidationError, readLaunchRequest } from './request.mjs'
import { payloadFailure, publishScope } from './scope.mjs'
import { migotoPaths, stageMigotoFiles } from './migoto-layout.mjs'

// 只读查询共用启动的路径解析，但不会初始化 Wine 或执行脚本。
const action = process.argv[2]
const launch = action === 'launch'
const payload = action === 'payload'
const session = process.argv[3]
const commandText = argv => argv.map(arg => /^[\w./:+-]+$/u.test(arg) ? arg : JSON.stringify(arg)).join(' ')
const report = { stage: 'preparation' }
let framed = false
let diagnosticPipeFailed = false

function closeDiagnosticPipe() {
  diagnosticPipeFailed = true
}

function diagnosticFrame(frame) {
  // 诊断端断开后不再投递；启动仍只按实际游戏结果退出。
  if (diagnosticPipeFailed || process.stdout.destroyed) return
  try {
    process.stdout.write(JSON.stringify(frame) + '\n')
  } catch {
    closeDiagnosticPipe()
  }
}

function reply(value) {
  const payload = JSON.stringify(value)
  writeSync(1, payload)
}

function useDiagnosticPipe(enabled) {
  framed = Boolean(enabled)
  if (framed) process.stdout.on('error', closeDiagnosticPipe)
}

async function verifyDx12Deployment(input) {
  const { dx12BridgeSource, dx12Source, verifyDx12Adapter, verifyDx12Library } = await import('./dx12-session.mjs')
  await dx12BridgeSource(input)
  if (input.mode === 'wwmi-dx12') {
    const { managedReshade, originalCore, originalPackage, verifyManagedReshade, verifyOriginalPackage } = await import('./wwmi-dx12.mjs')
    const reshade = managedReshade(input)
    await Promise.all([verifyOriginalPackage(originalPackage(input)), originalCore(input), reshade && verifyManagedReshade(reshade)])
  } else {
    await verifyDx12Library(dx12Source(input))
    if (input.mode === 'zzmidx12') await verifyDx12Adapter(input)
  }
}

async function deploy(input) {
  // Rust 已持有安装任务租约，复用启动时的校验和部署，不调用 Proton 或 Bridge。
  const { dataDir, taskId, options, deployment, stage } = input
  if (input.mode) await verifyDx12Deployment(input)
  else await stageMigotoFiles(migotoPaths(dataDir, taskId), stage, options, deployment)
  reply(null)
}

async function launchSession(plan, { diagnostics, target, migoto }) {
  // 预览不探测图形栈；只有实际的 DX12 会话需要宿主 Vulkan 证据。
  if (plan.dx12) {
    const { verifyDx12Runtime } = await import('./migoto-check.mjs')
    await verifyDx12Runtime(plan, migoto.vulkan64)
  }
  await runGame(plan, { settings: diagnostics, target, session }, report)
}

async function operate(input) {
  if (payload) {
    const { plan, diagnostics, target, pre } = input
    useDiagnosticPipe(diagnostics)
    return runPayload(plan, { settings: diagnostics, target, pre }, report)
  }
  if (action === 'validate') {
    // 可修正的配置错误作为回执返回，保存窗口能直接显示对应的本地化提示。
    return reply(launchValidationError(input))
  }
  const { profile, target, lockedPrefix, diagnostics, migoto } = input
  useDiagnosticPipe(launch && diagnostics)
  const config = readLaunchRequest(profile)
  if (action === 'paths') {
    // 路径独立于 Proton、包装器和启动参数是否可用。
    const { executable, cwd } = await gameFiles(target, config)
    return reply({ executable, cwd })
  }
  const request = { config, target, lockedPrefix, migoto }
  // 显式重检可在两级开关关闭时执行，不写入任何启动状态。
  if (action === 'migoto-check') {
    const { checkMigoto } = await import('./migoto-check.mjs')
    return reply(await checkMigoto(process.cwd(), request))
  }
  const plan = await planGame(process.cwd(), request)
  if (!launch) return reply({ command: commandText(plan.command) })
  // 外层持有运行租约，组内执行器只运行前置、注册表和游戏命令。
  await launchSession(plan, { diagnostics, target, migoto })
  // 有采集器时 stdout 已是私有帧流；Rust 根据助手退出状态生成简短业务回执。
  if (!framed) reply({ completed: true })
}

try {
  // 只有确实加入专用 cgroup 的执行器才能解锁父进程持有的启动请求。
  if (payload) await publishScope(session)
  const input = JSON.parse(readFileSync(0, 'utf8'))
  if (action === 'deploy-migoto') await deploy(input)
  else await operate(input)
} catch (error) {
  if (error === payloadFailure) {
    process.exitCode = 1
  } else {
    reportFailure(error)
  }
} finally {
  // 终帧必须排在外层后置脚本的状态之后，不能由组内进程提前发送。
  if (framed && report.captureUnavailable) diagnosticFrame({ kind: 'unavailable' })
  if (payload) report.capture?.counts(saveCounts)
  if (launch && framed && session && !diagnosticPipeFailed) publishCounts()
}

function saveCounts(frame) {
  // 文件中只有采集计数；活动进程的 stdout 仍直接交给 Rust。
  try {
    writeFileSync(join(session, 'counts'), JSON.stringify(frame), { flag: 'wx', mode: 0o600 })
  } catch {
    diagnosticFrame({ kind: 'unavailable' })
  }
}

function publishCounts() {
  try {
    diagnosticFrame(JSON.parse(readFileSync(join(session, 'counts'), 'utf8')))
  } catch (error) {
    if (error.code !== 'ENOENT') diagnosticFrame({ kind: 'unavailable' })
  }
}

function reportFailure(error) {
  const message = error instanceof LaunchError ? error.message : '无法准备或启动游戏，请检查运行环境。'
  const code = error?.cause?.code ?? error?.code
  if (framed && report.stage) {
    const category = error?.category ?? (typeof code === 'string' && Object.hasOwn(constants.errno, code) ? code : undefined)
    diagnosticFrame({ kind: 'failed', stage: report.stage, category })
  }
  process.exitCode = payload && report.stage === null ? 2 : 1
  // 监督器退出时 stderr 可能关闭，不能让诊断写入失败改掉后置脚本所需的退出类别。
  try {
    writeSync(2, 'SSMT4_GAME_FAILURE: ' + message + (typeof code === 'string' && /^E[A-Z0-9_]{1,30}$/.test(code) ? ' (' + code + ')' : '') + '\n')
  } catch {
    closeDiagnosticPipe()
  }
}
