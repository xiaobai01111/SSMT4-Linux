import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { join } from 'node:path'
import { hash } from './metadata-previous-generation.mjs'

export function browserProfilePath(env) {
  return join(env.XDG_DATA_HOME, 'ssmt4-linux/electron')
}

// 两种窗口用同一真实 Chromium 档案夹具，保持书签、偏好及草稿的磁盘布局一致。
export function seedBrowserArchive({ data, env, root }, origin, records) {
  const profile = browserProfilePath(env), index = join(data, 'Metadata/index.sqlite3')
  const worker = join(root, 'electron/entry/browser-maintenance.mjs')
  // 清除继承的 NODE_OPTIONS，避免宿主的 Node 参数影响独立档案进程。
  const browser = change => {
    const input = JSON.stringify({ page: origin, change })
    const output = execFileSync(env.SSMT4_ELECTRON, [`--user-data-dir=${profile}`, worker], {
      cwd: root, env: { ...env, NODE_OPTIONS: undefined, SSMT4_BROWSER_MAINTENANCE_PROFILE: profile },
      input, encoding: 'utf8', timeout: 15_000,
    })
    return JSON.parse(output)
  }
  // 离线种子走随程序交付的 Chromium 维护入口，从最后一次真实磁盘回读登记可信头。
  let initial
  for (const [role, after] of Object.entries(records)) initial = browser({ role, before: null, after })
  assert.deepEqual(initial, { records, unreadable: [], credentials: [] })
  const key = hash(origin)
  const roles = Object.keys(records).map(role => role.startsWith('draft:')
    ? ['browser-draft', `${key}:${role.slice(6)}`] : [`browser-${role}`, key])
  return { origin, initial, browser, profile, index, roles }
}
