import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { chmod, lstat, mkdir, readFile, readdir, readlink, rename, stat, writeFile } from 'node:fs/promises'
import { createConnection } from 'node:net'
import { basename, dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { DatabaseSync } from 'node:sqlite'

export const repo = fileURLToPath(new URL('../../../', import.meta.url))
export const gameId = 'wuthering-waves', channel = 'cn'
export const entry = 'Client/Binaries/Win64/Client-Win64-Shipping.exe'
export const contents = 'AC-012 fixture: not a program\n'
export const components = { proton: 'Proton', dxvk: 'DXVK' }
export const versionId = (kind, version = 'pinned') => `fixture-${kind}-${version}`

// 原生命令与窗口共享临时 HOME，这些调用必须读到实际登记和配置。
export function cli(env, args, input) {
  return JSON.parse(execFileSync(env.SSMT4_HOST_BINARY, args, {
    cwd: repo, env, input, encoding: 'utf8', timeout: 15_000,
  }))
}

export async function fixture(env) {
  const { active, resourceMissing, resourceBusy } = cli(env, ['storage-bootstrap'])
  assert.equal(active.data, join(env.HOME, '.SSMT4-Linux'))
  assert.notEqual(resourceBusy, true, '临时资源目录没有读到稳定状态')
  const registered = () => cli(env, ['resource-update', 'games']).find(row => row.id === gameId)
  // 已随包登记时不改资源；否则只从本地 Git 补充本轮窗口所用的游戏。
  if (!registered()) {
    cli(env, ['resource-update', resourceMissing ? 'restore-local-git' : 'local-git', join(repo, 'resource'), 'HEAD'])
    assert.ok(registered(), '缺少已登记的鸣潮测试资源')
  }
  cli(env, ['ui-preferences', 'language', 'en'])
  cli(env, ['ui-preferences', 'home-games', 'select', gameId])
  execFileSync('python3', ['-B', 'src-rust/tests/fixtures', 'game.import_access', 'seed-components'], { cwd: repo, env, timeout: 15_000 })
  // 固定选择来自真实组件登记，不能在页面自行构造候选版本。
  const component = (kind, version = 'pinned') => {
    const item = cli(env, [`ui-${kind}`, 'local']).versions.find(row => row.id === versionId(kind, version))
    assert.ok(item?.managed && item.packageType === 'binary', `组件未实际登记：${kind}/${version}`)
    assert.equal(item.path, join(active.data, components[kind], 'Fixture', version))
    return item
  }
  const pins = Object.fromEntries(Object.keys(components).map(kind => [kind, component(kind)]))
  assert.ok(Object.values(pins).every(item => !item.missing))
  // 没有手工入口；必须由已登记的本体解析真实路径。固定配置由原生保存入口提交。
  const profile = {
    info: { displayName: 'Private recovery fixture' },
    launch: { args: '${DXVK_DIR}' },
    runtime: { mode: 'proton', proton: { version: `local:${pins.proton.id}`, pressureVessel: false },
      dxvk: { version: `local:${pins.dxvk.id}` } },
  }
  const saved = cli(env, ['ui-game-profile', 'save', gameId], JSON.stringify(profile))
  assert.deepEqual(saved, profile)
  const parent = join(env.HOME, 'external storage'), root = join(parent, 'original game')
  const executable = join(root, entry)
  // 入口虽可读且有执行位，却只是内容哨兵，不会运行玩家的程序。
  try {
    await mkdir(dirname(executable), { recursive: true, mode: 0o700 })
    await writeFile(executable, contents, { mode: 0o700, flag: 'wx' })
  } catch (cause) {
    throw new Error('无法布置外部游戏目录及入口哨兵', { cause })
  }
  return { parent, root, executable, profile, gameName: registered().name, pins, component, database: join(active.config, 'ssmt4.sqlite3') }
}

// 与原生登记夹具相同：每条私有套接字只提交一帧并读一个真实回执。
export async function hostRequest(socket, op, fields) {
  const connection = createConnection(socket).setEncoding('utf8')
  connection.setTimeout(4_000, () => connection.destroy(new Error(`宿主请求超时：${op}`)))
  const requestFrame = JSON.stringify({ op, ...fields })
  connection.end(`${requestFrame}\n`)
  let frame = ''
  for await (const chunk of connection) frame += chunk
  const reply = JSON.parse(frame)
  assert.ok(Object.hasOwn(reply, 'value'), `${op}：${frame.trim()}`)
  return reply.value
}

// 用 lstat 记录链接本身；只查目标文件会漏掉映射条目被重新创建。
export async function identity(path) {
  const { dev, ino } = await lstat(path, { bigint: true })
  return [dev, ino]
}

// 前缀包含目录、链接和可能并非 UTF-8 的用户数据；按原类型比较。
export async function prefixTree(path) {
  const info = await lstat(path, { bigint: true })
  const entry = [info.dev, info.ino, info.mode]
  if (info.isDirectory()) {
    return [...entry, await Promise.all((await readdir(path)).sort().map(async name => [name, await prefixTree(join(path, name))]))]
  }
  return [...entry, info.isSymbolicLink() ? await readlink(path) : await readFile(path)]
}

// 配置按原始字节回读，不能把重新序列化后等价的写入当成文件未动。
export function storedBinding(database) {
  const connection = new DatabaseSync(database, { readOnly: true })
  try {
    const registration = connection.prepare('SELECT * FROM game_directory_imports WHERE game_id=?')
    registration.setReadBigInts(true)
    return [
      registration.get(gameId),
      connection.prepare('SELECT CAST(profile AS BLOB) AS bytes FROM game_launch_profiles WHERE game_id=?').get(gameId).bytes,
    ]
  } finally { connection.close() }
}

// 只移动夹具的真实 inode，并在每一轮观察结束后归回原位置。
export async function relocated(path, action) {
  const moved = join(dirname(path), `.${basename(path)}.away`)
  await rename(path, moved).catch(cause => {
    throw new Error(`无法移开离线夹具：${path}`, { cause })
  })
  try { await action() } finally { await rename(moved, path) }
}

// 先证明测试用户确实被内核拒绝，再由窗口触发同一故障。
export async function denied(path, executable, action) {
  await chmod(path, 0o000)
  try {
    assert.equal((await stat(path)).mode & 0o777, 0)
    await assert.rejects(readFile(executable), { code: 'EACCES' })
    await action()
  } finally { await chmod(path, 0o700) }
}
