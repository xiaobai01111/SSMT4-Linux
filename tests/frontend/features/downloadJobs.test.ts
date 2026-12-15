import assert from 'node:assert/strict'
import test from 'node:test'
import type { GameDownloadJob, GameInstallProgress } from '../../../src/desktop/bridge.ts'
import { translate } from '../../../src/shared/translate.ts'
import { jobProgress } from '../../../src/features/downloads/jobs.ts'

const text = translate.bind(null, 'zh-CN')

test('安装比例来自当前阶段，未知计数和网络总量不填入安装进度', () => {
  // 归档已全部收到，但尚未得到解包计数，界面只能显示阶段名。
  const job: GameDownloadJob = {
    jobId: '1', gameId: 'demo', name: 'Demo', kind: 'game', phase: 'extracting', received: 99, total: 99,
    processedEntries: null, bytesPerSecond: 0, etaSeconds: null, error: null,
  }
  assert.deepEqual(jobProgress(job, text), { label: '解压文件' })
  const installProgress: GameInstallProgress = { stage: 'assembling', entries: 1, totalEntries: 4, bytes: 512, totalBytes: 1024, elapsedMs: 1500 }
  const row = jobProgress({ ...job, installProgress }, text)
  assert.equal(row.percent, 50)
  // 重启后下载已满，公开阶段仍允许暂停，但进度条取实际的缓存校验量。
  const restored = jobProgress({ ...job, phase: 'downloading', installProgress: { ...installProgress, stage: 'verifyingMedia' } }, text)
  assert.deepEqual(restored, { ...row, label: '校验下载文件' })
  assert.match(row.detail!, /1 \/ 4.*512 B.*1 KiB.*00:00:01/)
  // 元数据核对只计条目，包括重放后开始新阶段的真实零值。
  assert.equal(jobProgress({ ...job, installProgress: { ...installProgress, stage: 'checkingMedia', bytes: 0, totalBytes: null } }, text).percent, 25)
})
