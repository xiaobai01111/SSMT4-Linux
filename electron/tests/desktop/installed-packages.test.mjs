import assert from 'node:assert/strict'
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { test } from 'node:test'
import { installedPackages } from '../../desktop/installed-packages.mjs'

async function fixtureRoot(t) {
  // 所有路径（包括可执行文件）都在临时根内，不访问运行测试的主机数据库。
  const root = await mkdtemp(join(tmpdir(), 'ssmt4-packages-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  return root
}

async function fixtureDirectory(root, relative) {
  return mkdir(join(root, relative), { recursive: true }).catch(cause => {
    throw new Error(`无法创建测试夹具目录：${relative}`, { cause })
  })
}

async function fixtureFile(root, relative, contents = '', mode = 0o600) {
  const path = join(root, relative)
  await fixtureDirectory(root, dirname(relative))
  await writeFile(path, contents, { mode }).catch(cause => {
    throw new Error(`无法写入测试夹具：${relative}`, { cause })
  })
  return path
}

async function fakeRpm(root, program, location = 'usr/bin/rpm') {
  // 使用真实的进程和管道；记录每次参数以发现意外的第二次查询。
  return fixtureFile(root, location, `#!${process.execPath}
const args = JSON.stringify(process.argv.slice(2))
require('node:fs').appendFileSync(process.argv[1] + '.args', args + '\\n')
${program}
`, 0o700)
}

test('合并已安装的 DEB、ALPM、RPM 包名，不把残留记录当成安装', async t => {
  const root = await fixtureRoot(t)
  // hold 和待卸载是期望状态；配置残留、半安装和需要重装并非完整安装。
  await fixtureFile(root, 'var/lib/dpkg/status', [
    'Package: libarchive13t64\r\nStatus: hold ok installed',
    'Package: libarchive13t64\r\nStatus: install ok installed',
    'Status: deinstall ok installed\r\nPackage: libc-bin',
    'Package: old-deb\r\nStatus: deinstall ok config-files',
    'Package: pending-deb\r\nStatus: install ok unpacked',
    'Package: broken-deb\r\nStatus: install reinstreq installed',
    'Package: no-status\r\nDescription: continuation\r\n Status: install ok installed',
  ].join('\r\n\r\n'))
  // 版本可能有 epoch 或小数修订号；相同形状的普通文件不是已安装条目。
  await fixtureFile(root, 'var/lib/pacman/local/ALPM_DB_VERSION', '9\n')
  await fixtureFile(root, 'var/lib/pacman/local/vulkan-icd-loader-1:1.4.0-2.1/desc', '%NAME%\nvulkan-icd-loader\n')
  await fixtureFile(root, 'var/lib/pacman/local/libarchive-3.8.1-1/desc', '%NAME%\nlibarchive\n')
  await fixtureFile(root, 'var/lib/pacman/local/archive-copy-1-1')
  await fixtureDirectory(root, 'var/lib/pacman/local/backup')
  // 并存旧路径时也只查询选中的数据库；公钥和诊断文字不属于安装包。
  await fixtureFile(root, 'usr/lib/sysimage/rpm/rpmdb.sqlite', 'rpm fixture')
  await fixtureFile(root, 'var/lib/rpm/Packages', 'old rpm fixture')
  const program = await fakeRpm(root, `console.log('libarchive\\nSDL2\\ngpg-pubkey\\ninvalid output')`)
  assert.deepEqual(await installedPackages(root), new Set(['libarchive13t64', 'libc-bin', 'vulkan-icd-loader', 'libarchive', 'SDL2']))
  const args = JSON.parse(await readFile(`${program}.args`, 'utf8'))
  assert.deepEqual(args, ['--query', '--all', '--queryformat', '%{NAME}\\n', '--dbpath', join(root, 'usr/lib/sysimage/rpm'), '--noplugins'])
})

test('兼容旧版 RPM 数据库位置和固定的 /bin/rpm 程序', async t => {
  const root = await fixtureRoot(t)
  // NDB 也存放在旧路径，不一定使用 Berkeley DB 的文件名。
  await fixtureFile(root, 'var/lib/rpm/Packages.db', 'rpm fixture')
  await fakeRpm(root, `console.log('vulkan-loader')`, 'bin/rpm')
  assert.deepEqual(await installedPackages(root), new Set(['vulkan-loader']))
})

test('RPM 旁路文件和没有版本标记的 ALPM 目录不产生证据', async t => {
  const root = await fixtureRoot(t)
  // 只有 SQLite 的辅助文件时不得运行 RPM，以免查询创建一个新数据库。
  await fixtureFile(root, 'var/lib/rpm/rpmdb.sqlite-wal')
  await fixtureDirectory(root, 'var/lib/rpm/Packages')
  await fixtureDirectory(root, 'var/lib/pacman/local/leftover-1.0-1')
  const program = await fakeRpm(root, `console.log('must-not-run')`)
  assert.deepEqual(await installedPackages(root), new Set())
  await assert.rejects(() => readFile(`${program}.args`), { code: 'ENOENT' })
})

test('数据库读取或查询失败不返回部分结果', async t => {
  const root = await fixtureRoot(t)
  // 用路径类型错误模拟读取失败，不依赖测试进程是否以 root 运行。
  await fixtureDirectory(root, 'var/lib/dpkg/status')
  await fixtureFile(root, 'var/lib/pacman/local')
  await fixtureFile(root, 'var/lib/rpm/Packages', 'rpm fixture')
  await fakeRpm(root, `console.log('partial-result'); process.exitCode = 1`)
  assert.deepEqual(await installedPackages(root), new Set())
})

test('RPM 超量输出不抹去 DEB 的正向证据', async t => {
  const root = await fixtureRoot(t)
  await fixtureFile(root, 'var/lib/dpkg/status', 'Package: coreutils\nStatus: install ok installed\n')
  await fixtureFile(root, 'var/lib/rpm/Packages', 'rpm fixture')
  // 开头是合法的包名，也不能采纳超限时留存的输出。
  await fakeRpm(root, `console.log('rpm-only\\n'.repeat(150000))`)
  assert.deepEqual(await installedPackages(root), new Set(['coreutils']))
})

test('RPM 查询挂起时放弃已输出的包名', { timeout: 6000 }, async t => {
  const root = await fixtureRoot(t)
  await fixtureFile(root, 'var/lib/rpm/Packages', 'rpm fixture')
  // 子进程输出了一行之后仍不退出；测试上限高于产品查询上限。
  await fakeRpm(root, `console.log('partial-result'); setInterval(() => {}, 1000)`)
  assert.deepEqual(await installedPackages(root), new Set())
})
