import { expect, onTestFinished, test, vi } from 'vitest'
import { h } from 'vue'
import GameInstallSettings from '../../../src/components/games/install/GameInstallSettings.vue'
import { useGameInstallStatus } from '../../../src/composables/games/useGameInstallStatus'
import type { GameDownloadJob, GameReleaseChoice } from '../../../src/desktop/bridge'
import { useVersionJobsStore } from '../../../src/stores/downloads/versionJobs'
import { mountSurface } from '../support/mount'
import { button, installed, installStatus, t } from './fixtures'

const release: GameReleaseChoice = { version: '2.1.0', channel: 'stable', quality: 'high' }
const transfer: GameDownloadJob = {
  jobId: installed.jobId, gameId: 'atlas', kind: 'game', name: 'Atlas', phase: 'downloading', actions: ['pause', 'cancel'],
  received: 25, total: 100, bytesPerSecond: 5, etaSeconds: 15, processedEntries: null, error: null,
}

test('安装发行版后显示同代任务的实时进度，并把暂停与继续交给宿主', async () => {
  // 冻结的安装状态只含旧进度；共享下载账本是同一父任务的实时来源。
  let active: GameDownloadJob | null = null
  const gameStatus = vi.fn(async () => ({ value: installStatus(active ? {
    job: { ...transfer, received: 1 }, pendingLocation: { gameDir: '/planned/atlas', prefix: '/planned/prefix' },
  } : { options: { folder: 'atlas', revision: 'r1', default: release, releases: [release] } }) }))
  // 三个命令在宿主快照中生效；后续账本读取遵从最新回执。
  const enqueueGame = vi.fn(async () => ({ value: active = transfer }))
  const pause = vi.fn(async () => ({ value: active = { ...transfer, phase: 'paused', actions: ['resume', 'cancel'] } }))
  const resume = vi.fn(async () => ({ value: active = transfer }))
  const list = vi.fn(async (scope: 'active' | 'history') => ({ value: scope === 'active'
    ? { items: active ? [active] : [], nextCursor: null }
    : { items: [], nextCursor: null, historyRevision: '1' } }))
  const { root, pinia } = await mountSurface({ setup() {
    const { status, reading, readError, refresh } = useGameInstallStatus(() => 'atlas')
    return () => h(GameInstallSettings, { gameId: 'atlas', status: status.value, reading: reading.value,
      readError: readError.value, refresh })
  } }, { globals: { ssmt4Desktop: { downloads: { gameStatus, enqueueGame, pause, resume, list } } } })
  const jobs = useVersionJobsStore(pinia)
  jobs.restore()
  // 根页面通常管理这段生命周期；独立安装页只负责查询和发出操作。
  onTestFinished(() => jobs.stop())
  // 单一发行版由真实选择器预选，提交仍必须等待宿主接受。
  const start = await vi.waitFor(() => {
    const submit = button(root, 'game.settings.installTab')
    expect(submit.disabled).toBe(false)
    return submit
  })
  start.click()
  await vi.waitFor(() => expect(root.querySelector('progress')?.value).toBe(25))
  expect(enqueueGame).toHaveBeenCalledExactlyOnceWith('atlas', 'stable', 'high')
  // 活动下载位置是安装计划，不能提早标注为实际安装位置。
  const locations = [...root.querySelectorAll('.path-list dt')].map(el => el.textContent?.trim())
  expect(locations).toContain(t('game.install.plannedGameDirectory'))
  expect(locations).not.toContain(t('game.install.gameDirectory'))
  expect(root.textContent).toContain('/planned/prefix')

  // 暂停与继续处理父任务号，不把队列项索引用作宿主身份。
  await vi.waitFor(() => expect(button(root, 'download.action.pause').disabled).toBe(false))
  button(root, 'download.action.pause').click()
  await vi.waitFor(() => expect(button(root, 'download.action.resume').disabled).toBe(false))
  expect(pause).toHaveBeenCalledExactlyOnceWith(installed.jobId)
  button(root, 'download.action.resume').click()
  await vi.waitFor(() => expect(button(root, 'download.action.pause').disabled).toBe(false))
  expect(resume).toHaveBeenCalledExactlyOnceWith(installed.jobId)
})
