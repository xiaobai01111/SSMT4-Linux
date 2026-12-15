import assert from 'node:assert/strict'
import test from 'node:test'
import { mkdtemp, rm, symlink, lstat } from 'node:fs/promises'
import { join } from 'node:path'
import { tmpdir } from 'node:os'
import { prepareMinidump } from '../../../electron/ipc/probes.mjs'
import { configureMinidumps } from '../../../src/windows/minidump.ts'

function localMinidumps(options) {
  return configureMinidumps(options, () => prepareMinidump(options.app.getAppPath()))
}

test('只有本次明确同意才启动本地 Crashpad；私有目录不能被链接替换', async t => {
  const root = await mkdtemp(join(tmpdir(), 'ssmt4-minidump-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  // 环境开关属于进程，退出此用例后必须恢复原值（包括未设置）。
  for (const key of ['SSMT4_LOCAL_MINIDUMPS', 'SSMT4_METADATA_PROFILE', 'SSMT4_DESKTOP_BUSINESS']) {
    const original = process.env[key]
    t.after(() => { if (original === undefined) delete process.env[key]; else process.env[key] = original })
  }
  // 直接运行本地测试助手，不能把临时档案发送到开发者已经打开的桌面。
  delete process.env.SSMT4_DESKTOP_BUSINESS
  process.env.SSMT4_METADATA_PROFILE = root
  let started, location, answer = 0
  const prompts = []
  const options = { app: { getPath: () => root, getAppPath: () => process.cwd(), setPath: (_, value) => { location = value } },
    crashReporter: { start: value => { started = value } }, sessionId: 'real-session',
    dialog: { showMessageBox(prompt) { prompts.push(prompt); return { response: answer } } } }
  // 未显式选择时不能弹窗；即使设置开关，默认按钮仍表示拒绝。
  delete process.env.SSMT4_LOCAL_MINIDUMPS
  assert.equal(await localMinidumps(options), false)
  assert.equal(prompts.length, 0)
  process.env.SSMT4_LOCAL_MINIDUMPS = '1'
  assert.equal(await localMinidumps(options), false)
  assert.deepEqual(prompts.at(-1).buttons, ['不开启', '仅本次开启'])
  assert.equal(await localMinidumps({ ...options, language: 'en' }), false)
  assert.deepEqual(prompts.at(-1).buttons, ["Don't enable", 'Enable for this session only'])
  assert.equal(prompts.at(-1).defaultId, 0)
  assert.equal(prompts.at(-1).cancelId, 0)
  assert.match(prompts.at(-1).detail, /diagnostic-minidumps/)
  assert.equal(started, undefined)
  // 模拟配置目录中已有的链接；用户同意并不能使它成为可信转储目录。
  const path = join(root, 'diagnostic-minidumps')
  await symlink(root, path)
  answer = 1
  await assert.rejects(localMinidumps(options), /权限/)
  assert.equal(started, undefined)
  await rm(path)
  // 链接移除后应创建仅本用户可访问的目录，并且不向 Crashpad 提交上传地址。
  assert.equal(await localMinidumps(options), true)
  assert.equal(location, path)
  assert.equal((await lstat(path)).mode & 0o777, 0o700)
  assert.deepEqual(started, { uploadToServer: false, globalExtra: { ssmt4_session: 'real-session' } })
})
