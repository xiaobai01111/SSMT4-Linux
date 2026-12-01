import assert from 'node:assert/strict'
import { mkdir, mkdtemp, rm, symlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import test from 'node:test'
import { supplementDependencies } from '../../desktop/dependency-evidence.mjs'

async function fixture(t) {
  // 隔离系统目录、主目录和包数据库，避免测试结果依赖宿主实际安装情况。
  const root = await mkdtemp(join(tmpdir(), 'ssmt4-dependencies-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  return { root, home: join(root, 'home'), env: {}, query: async () => new Set() }
}

async function directory(path) {
  // 单独报告夹具路径错误，避免把测试环境故障与补证行为混淆。
  await mkdir(path, { recursive: true }).catch(cause => {
    throw new Error(`无法创建测试夹具目录：${path}`, { cause })
  })
}

async function file(path, mode = 0o700) {
  await directory(dirname(path))
  // 刻意不是能运行的程序：这里只检测实体证据，不要求候选能启动。
  await writeFile(path, 'fixture', { mode }).catch(cause => {
    throw new Error(`无法写入测试夹具文件：${path}`, { cause })
  })
}

const keys = ['libarchive', 'vulkan', 'bsdtar', 'getent', 'umu', 'systemdRun', 'systemctl', 'systemdUser',
  'cgroup', 'bwrap', 'gamemode', 'mangohud', 'gamescope', 'cp', 'electron']
const statuses = (status, selection = keys) => Object.fromEntries(selection.map(key => [key, status]))

// 按真实拆包分别构造证据，不能用一个发行版的同名命令代替其他发行版。
const distributions = [
  ['Debian', ['libarchive13t64', 'libarchive-tools', 'libc-bin', 'umu-launcher', 'libvulkan1'], ['libarchive', 'bsdtar', 'getent', 'umu', 'vulkan']],
  ['Arch', ['libarchive', 'vulkan-icd-loader', 'bubblewrap-suid', 'coreutils'], ['libarchive', 'bsdtar', 'vulkan', 'bwrap', 'cp']],
  ['Fedora', ['python3-umu-launcher', 'glibc-common', 'coreutils-single', 'mesa-vulkan-drivers'], ['umu', 'getent', 'cp', 'vulkan']],
  ['openSUSE', ['libarchive13', 'bsdtar', 'libvulkan_radeon', 'gamemoded'], ['libarchive', 'bsdtar', 'vulkan', 'gamemode']],
]
for (const [distribution, names, found] of distributions) {
  test(`${distribution} 已安装包只补充正向证据`, async t => {
    const options = await fixture(t)
    // 冻结宿主回执，避免补证时改变原始状态对象。
    const snapshot = Object.freeze({ ...statuses('unknown'), cp: 'unavailable' })
    const query = t.mock.fn(async () => new Set(names))
    assert.deepEqual(await supplementDependencies(snapshot, { ...options, query }), { ...snapshot, ...statuses('present', found) })
    // 同一个快照中的所有依赖共享一次包查询。
    assert.equal(query.mock.callCount(), 1)
  })
}

test('保留原生可用状态，不从安装包推断服务或不相关组件', async t => {
  const options = await fixture(t)
  const snapshot = { ...statuses('unavailable'), cp: 'available', systemdUser: 'unknown' }
  // systemd 包和工具存在不能证明用户总线可连接；只有工具状态可以被补证。
  const names = ['coreutils', 'systemd', 'cgroup-tools', 'electron', 'bsdtar', 'libarchive-devel', 'mesa', 'vulkan-tools', 'umu-launcher-doc']
  const result = await supplementDependencies(snapshot, { ...options, query: async () => new Set(names) })
  assert.deepEqual(result, { ...snapshot, bsdtar: 'present', systemdRun: 'present', systemctl: 'present' })
})

test('没有待补证组件时不查询，也不添加快照未包含的键', async t => {
  const query = t.mock.fn(async () => new Set(['libarchive']))
  const snapshot = { umu: 'available', systemdUser: 'unknown' }
  assert.deepEqual(await supplementDependencies(snapshot, { query }), snapshot)
  assert.equal(query.mock.callCount(), 0)
})

test('从非 PATH 的系统与用户安装位置发现程序，即使包查询失败', async t => {
  const { root, home } = await fixture(t)
  const state = join(home, '.local/state')
  const installed = [
    join(root, 'usr/local/bin/bsdtar'), join(root, 'run/current-system/sw/bin/getent'),
    join(root, 'run/current-system/profile/bin/umu-run'), join(root, 'nix/var/nix/profiles/default/bin/systemd-run'),
    join(root, 'etc/profiles/per-user/fixture/bin/systemctl'), join(home, '.local/bin/bwrap'),
    join(home, '.nix-profile/bin/gamemoderun'), join(home, '.guix-profile/bin/mangohud'),
    join(home, '.guix-home/profile/bin/gamescope'), join(state, 'nix/profiles/profile/bin/cp'),
  ]
  await Promise.all(installed.map(path => file(path)))
  // 原生进程可能使用精简环境；补证不要求这些位置出现在 PATH。
  const env = { PATH: '', USER: 'fixture' }
  const query = () => Promise.reject(new Error('包数据库暂不可查询'))
  const snapshot = statuses('unknown')
  const found = ['bsdtar', 'getent', 'umu', 'systemdRun', 'systemctl', 'bwrap', 'gamemode', 'mangohud', 'gamescope', 'cp']
  assert.deepEqual(await supplementDependencies(snapshot, { root, home, env, query }), { ...snapshot, ...statuses('present', found) })
})

test('仅当前 profile 的普通可执行文件及其有效链接构成文件证据', async t => {
  const options = await fixture(t)
  const state = join(options.root, 'state')
  const active = join(state, 'nix/profile/bin')
  const target = join(options.root, 'store/umu-run')
  await Promise.all([
    file(target), file(join(active, 'bwrap'), 0o600), directory(join(active, 'bsdtar')),
    file(join(state, 'nix/profiles/profile-1-link/bin/gamemoderun')),
    file(join(options.root, 'outside/gamescope')),
  ])
  // 当前 profile 的链接可指向 store；坏链接和 store 中未激活的文件不能算证据。
  await symlink(target, join(active, 'umu-run'))
  await symlink(join(active, 'missing'), join(active, 'mangohud'))
  const snapshot = statuses('unavailable', ['umu', 'bsdtar', 'bwrap', 'gamemode', 'mangohud', 'gamescope'])
  // 即使 PATH 中有可执行文件，也应由原生探测判定实际运行位置。
  const env = { PATH: join(options.root, 'outside'), XDG_STATE_HOME: state }
  assert.deepEqual(await supplementDependencies(snapshot, { ...options, env }), { ...snapshot, umu: 'present' })
})
