import assert from 'node:assert/strict'
import { mkdtemp, mkdir, readFile, rm, symlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { autostart, installDesktopLauncher } from '../../desktop/autostart.mjs'

test('登录项使用图形会话的配置目录，包含工作目录并保留特殊字符', async t => {
  const root = await mkdtemp(join(tmpdir(), 'ssmt4 $folder% '))
  t.after(() => rm(root, { recursive: true, force: true }))
  const env = { HOME: root, XDG_CONFIG_HOME: join(root, 'xdg') }
  const file = join(env.XDG_CONFIG_HOME, 'autostart/ssmt4-linux-launcher.desktop')
  // 模拟从生成的源码启动，与安装包的 launch 包装器不同。
  await mkdir(join(root, 'target/debug'), { recursive: true })
  await writeFile(join(root, 'target/debug/ssmt4-linux'), '', { mode: 0o700 })
  await mkdir(join(root, 'target/release'), { recursive: true })
  await writeFile(join(root, 'target/release/ssmt4-linux'), '', { mode: 0o700 })
  await mkdir(join(root, '.output/public'), { recursive: true })
  await writeFile(join(root, '.output/public/index.html'), '')
  const menu = await installDesktopLauncher(root, env)
  assert.match(await readFile(menu, 'utf8'), /target\/release\/ssmt4-linux" desktop$/m)
  assert.equal(await autostart(root, undefined, env), false)
  await autostart(root, true, env)
  // 路径中包含空格和字段替换符，须按桌面项的两层转义编码。
  const contents = await readFile(file, 'utf8')
  assert.match(contents, /^Exec=.*folder%% .*target\/release\/ssmt4-linux" desktop$/m)
  assert.ok(contents.includes('Path=' + root.replaceAll(' ', '\\s')))
  assert.equal(await autostart(root, undefined, env), true)
  await autostart(root, false, env)
  assert.equal(await autostart(root, undefined, env), false)
  // 同名非本应用文件属于用户，启用时也不能覆盖。
  await writeFile(file, '[Desktop Entry]\nName=Existing\n')
  await assert.rejects(autostart(root, true, env), /其他程序/)
  await rm(file)
  // 链接目标不存在不等于条目不存在；仍不能替换用户的链接。
  await symlink(join(root, 'not-yet-created.desktop'), file)
  await assert.rejects(autostart(root, true, env), /其他程序/)
})

test('安装态迁移旧受管登录项且仅使用稳定包装器，源码会话不能覆写', async t => {
  const home = await mkdtemp(join(tmpdir(), 'ssmt4-autostart-'))
  t.after(() => rm(home, { recursive: true, force: true }))
  // 下次登录只会保留外部镜像，不会保留本次启动的挂载目录。
  const root = join(home, 'temporary-mount', 'app')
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
  await assert.rejects(autostart(root, false, source), /已安装/)
  assert.equal(await readFile(file, 'utf8'), migrated)

  assert.equal(await autostart(root, false, installed), false)
  await assert.rejects(autostart(root, true, source), /已安装/)
  assert.equal(await autostart(root, undefined, installed), false)
})

test('Flatpak 登录项明确不可用且不写沙盒文件', async t => {
  const root = await mkdtemp(join(tmpdir(), 'ssmt4-flatpak-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  const env = { HOME: root, XDG_CONFIG_HOME: root, FLATPAK_ID: 'io.github.SSMT4Linux.SSMT4' }
  // 沙盒里的 XDG 目录即使可写，也不能为宿主桌面注册登录项。
  await assert.rejects(autostart(root, undefined, env), { code: 'AUTOSTART_UNAVAILABLE' })
  await assert.rejects(autostart(root, true, env), { code: 'AUTOSTART_UNAVAILABLE' })
  await assert.rejects(readFile(join(root, 'autostart/ssmt4-linux-launcher.desktop')), { code: 'ENOENT' })
})
