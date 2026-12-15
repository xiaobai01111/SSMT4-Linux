import assert from 'node:assert/strict'
import { mkdtemp, mkdir, readFile, rm, symlink, writeFile, stat } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { execFile } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { promisify } from 'node:util'
import { bindAutostart } from '../../../electron/ipc/settings.mjs'

const run = promisify(execFile)
const binary = fileURLToPath(new URL('../../../target/debug/ssmt4-linux', import.meta.url))

// 子进程使用独立 HOME 和环境，避免修改开发机的登录项或受宿主打包方式干扰。
async function autostart(root, enabled, env) {
  const args = ['ui-autostart']
  if (enabled !== undefined) args.push(enabled ? 'enable' : 'disable')
  const { stdout } = await run(binary, args, { cwd: root, env })
  return JSON.parse(stdout)
}

const unavailable = { error: '此运行方式不支持登录自启', errorCode: 'AUTOSTART_UNAVAILABLE' }

test('便携包通过公开入口登录自启，保留路径特殊字符和用户自有文件', async t => {
  const root = await mkdtemp(join(tmpdir(), 'ssmt4 $folder% '))
  t.after(() => rm(root, { recursive: true, force: true }))
  const env = { HOME: root, XDG_CONFIG_HOME: join(root, 'xdg') }
  const file = join(env.XDG_CONFIG_HOME, 'autostart/ssmt4-linux-launcher.desktop')
  // 与真实 tar 布局一致：入口自行定位资源，不依赖登录时的工作目录。
  await writeFile(join(root, 'SSMT4-Linux'), '', { mode: 0o700 })
  assert.equal(await autostart(root, undefined, env), false)
  await autostart(root, true, env)
  // 路径中包含空格和字段替换符，须按桌面项的两层转义编码。
  const contents = await readFile(file, 'utf8')
  assert.match(contents, /^Exec=.*folder%% .*\/SSMT4-Linux"$/m)
  assert.doesNotMatch(contents, /^Path=/m)
  assert.equal(await autostart(root, undefined, env), true)
  await autostart(root, false, env)
  assert.equal(await autostart(root, undefined, env), false)
  // 同名非本应用文件属于用户，启用时也不能覆盖。
  await writeFile(file, '[Desktop Entry]\nName=Existing\n')
  assert.equal(await autostart(root, true, env), null)
  await rm(file)
  // 链接目标不存在不等于条目不存在；仍不能替换用户的链接。
  await symlink(join(root, 'not-yet-created.desktop'), file)
  assert.equal(await autostart(root, true, env), null)
})

test('安装态迁移旧受管登录项且仅使用稳定包装器，源码会话不能覆写', async t => {
  const home = await mkdtemp(join(tmpdir(), 'ssmt4-autostart-'))
  t.after(() => rm(home, { recursive: true, force: true }))
  // 下次登录只会保留外部镜像，不会保留本次启动的挂载目录。
  const root = join(home, 'temporary-mount', 'app')
  await mkdir(root, { recursive: true })
  const config = join(home, 'autostart')
  const file = join(config, 'ssmt4-linux-launcher.desktop')
  const wrapper = join(home, 'SSMT4 v1% linux.AppImage')
  const source = { HOME: home, XDG_CONFIG_HOME: home }
  const installed = { ...source, SSMT4_INSTALLED_LAUNCHER: wrapper }
  await writeFile(wrapper, '', { mode: 0o700 })
  await mkdir(config)
  const legacy = '[Desktop Entry]\nX-SSMT4-Managed=true\nExec=/old/target/release/ssmt4-linux desktop\n'
  // GNOME 使用独立的停用键，迁移不能误把它当成已启用。
  await writeFile(file, legacy + 'X-GNOME-Autostart-enabled=false\n')
  assert.equal(await autostart(root, undefined, installed), false)
  assert.equal(await readFile(file, 'utf8'), legacy + 'X-GNOME-Autostart-enabled=false\n')

  await writeFile(file, legacy)
  assert.equal(await autostart(root, undefined, installed), true)
  const migrated = await readFile(file, 'utf8')
  assert.match(migrated, /^Exec=\/usr\/bin\/env -- "[^"\n]+\/SSMT4 v1%% linux\.AppImage"$/m)
  assert.doesNotMatch(migrated, /temporary-mount|^Path=|^Icon=/m)
  assert.deepEqual(await autostart(root, false, source), unavailable)
  assert.equal(await readFile(file, 'utf8'), migrated)

  assert.equal(await autostart(root, false, installed), false)
  assert.deepEqual(await autostart(root, true, source), unavailable)
  assert.equal(await autostart(root, undefined, installed), false)
})

test('临时开发桌面不登记菜单，不读取或修改已有的登录项', async t => {
  const home = await mkdtemp(join(tmpdir(), 'ssmt4-dev-login-'))
  t.after(() => rm(home, { recursive: true, force: true }))
  const file = join(home, 'autostart/ssmt4-linux-launcher.desktop')
  const env = { HOME: home, XDG_DATA_HOME: home, XDG_CONFIG_HOME: home, SSMT4_DESKTOP_PORT: '3000' }
  // 即使继承了安装环境，也不能在读取设置时迁移旧条目，或在切换开关时覆盖它。
  const wrapper = join(home, 'SSMT4-Linux')
  await writeFile(wrapper, '', { mode: 0o700 })
  await mkdir(join(home, 'autostart'))
  const legacy = '[Desktop Entry]\nX-SSMT4-Managed=true\nExec=/previous/launcher\n'
  await writeFile(file, legacy)
  for (const enabled of [undefined, true, false]) {
    assert.deepEqual(await autostart(home, enabled, { ...env, SSMT4_INSTALLED_LAUNCHER: wrapper }), unavailable)
  }
  assert.equal(await readFile(file, 'utf8'), legacy)
  await assert.rejects(() => stat(join(home, 'applications/ssmt4-linux.desktop')), { code: 'ENOENT' })
})

test('Flatpak 登录项明确不可用且不写沙盒文件', async t => {
  const root = await mkdtemp(join(tmpdir(), 'ssmt4-flatpak-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  const env = { HOME: root, XDG_CONFIG_HOME: root, FLATPAK_ID: 'io.github.SSMT4Linux.SSMT4' }
  // 沙盒里的 XDG 目录即使可写，也不能为宿主桌面注册登录项。
  assert.deepEqual(await autostart(root, undefined, env), unavailable)
  assert.deepEqual(await autostart(root, true, env), unavailable)
  await assert.rejects(() => stat(join(root, 'autostart/ssmt4-linux-launcher.desktop')), { code: 'ENOENT' })
})

test('自启 IPC 拒绝非法参数和子帧，连续变更按提交顺序交付给同一宿主', async t => {
  const root = await mkdtemp(join(tmpdir(), 'ssmt4-login-ipc-'))
  const saved = process.env
  // 即使本地测试由开发桌面启动，也不能触及当前用户或开发端口的真实登录项。
  process.env = { SSMT4_HOST_BINARY: binary, HOME: root, XDG_CONFIG_HOME: 'relative' }
  t.after(() => {
    process.env = saved
    return rm(root, { recursive: true, force: true })
  })
  await writeFile(join(root, 'SSMT4-Linux'), '', { mode: 0o700 })
  const page = new URL('file:///app/index.html')
  let invoke
  const contents = { mainFrame: { url: page.href }, ipc: { handle(channel, call) {
    assert.equal(channel, 'ssmt4:autostart')
    invoke = call
  } } }
  bindAutostart(contents, page, { root })
  const frame = { sender: contents, senderFrame: contents.mainFrame }
  assert.equal(await invoke(frame, 'enable'), null)
  assert.equal(await invoke(frame, true, false), null)
  assert.equal(await invoke({ ...frame, senderFrame: { url: page.href } }, true), null)
  // 相对 XDG 配置路径回退到 HOME。第一次读取不能创建禁用条目。
  const file = join(root, '.config/autostart/ssmt4-linux-launcher.desktop')
  assert.equal(await invoke(frame), false)
  await assert.rejects(() => stat(file), { code: 'ENOENT' })
  assert.deepEqual(await Promise.all([invoke(frame, true), invoke(frame), invoke(frame, false), invoke(frame)]), [true, true, false, false])
  assert.equal((await stat(file)).mode & 0o777, 0o600)
  assert.match(await readFile(file, 'utf8'), /^Hidden=true$/m)
  // 由其他程序管理时保留原件，受信主帧也不能覆盖。
  await writeFile(file, '[Desktop Entry]\nName=Existing\n')
  assert.equal(await invoke(frame, true), null)
  assert.equal(await readFile(file, 'utf8'), '[Desktop Entry]\nName=Existing\n')
})
