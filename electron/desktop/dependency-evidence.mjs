import { constants } from 'node:fs'
import { access, stat } from 'node:fs/promises'
import { homedir } from 'node:os'
import { isAbsolute, join } from 'node:path'
import { installedPackages } from './installed-packages.mjs'

// 包名只表明相关组件存在；不同发行版的拆包不保证入口、服务或 ABI 匹配。
const components = {
  libarchive: { aliases: ['libarchive', 'libarchive13', 'libarchive13t64'] },
  vulkan: { aliases: ['libvulkan1', 'vulkan-loader', 'vulkan-icd-loader', 'mesa-vulkan-drivers',
    'vulkan-intel', 'vulkan-radeon', 'vulkan-nouveau', 'vulkan-swrast', 'vulkan-virtio',
    'libvulkan_intel', 'libvulkan_radeon', 'libvulkan_lvp', 'libvulkan_nouveau'] },
  bsdtar: { program: 'bsdtar', aliases: ['libarchive-tools', 'bsdtar', 'libarchive'] },
  getent: { program: 'getent', aliases: ['libc-bin', 'glibc', 'glibc-common'] },
  umu: { program: 'umu-run', aliases: ['umu-launcher', 'python3-umu-launcher'] },
  systemdRun: { program: 'systemd-run', aliases: ['systemd'] },
  systemctl: { program: 'systemctl', aliases: ['systemd'] },
  bwrap: { program: 'bwrap', aliases: ['bubblewrap', 'bubblewrap-suid'] },
  gamemode: { program: 'gamemoderun', aliases: ['gamemode', 'gamemode-daemon', 'gamemoded', 'libgamemode0', 'libgamemodeauto0'] },
  mangohud: { program: 'mangohud', aliases: ['mangohud'] },
  gamescope: { program: 'gamescope', aliases: ['gamescope'] },
  cp: { program: 'cp', aliases: ['coreutils', 'coreutils-single'] },
}

const systemBins = ['/usr/local/bin', '/usr/local/sbin', '/usr/bin', '/usr/sbin', '/bin', '/sbin',
  '/run/current-system/sw/bin', '/run/current-system/profile/bin', '/nix/var/nix/profiles/default/bin']
const homeBins = ['.local/bin', '.nix-profile/bin', '.guix-profile/bin', '.guix-home/profile/bin']

function programDirectories(root, home, { USER = '', XDG_STATE_HOME = '' }) {
  // 只检查常用绝对位置和当前 profile，不遍历 store 或历史世代。
  const dirs = systemBins.map(path => join(root, path))
  if (/^\w[\w.-]*$/.test(USER)) dirs.push(join(root, 'etc/profiles/per-user', USER, 'bin'))
  if (isAbsolute(home)) dirs.push(...homeBins.map(path => join(home, path)))
  const state = isAbsolute(XDG_STATE_HOME) ? XDG_STATE_HOME : join(home, '.local/state')
  // 新版 Nix 可以用 XDG 下的 profile 链接，也可以直接使用默认的当前 profile。
  if (isAbsolute(state)) dirs.push(join(state, 'nix/profile/bin'), join(state, 'nix/profiles/profile/bin'))
  return dirs
}

async function hasProgram(program, dirs) {
  // stat 跟随 profile 的符号链接；只确认普通文件及执行权限，不运行候选。
  for (const dir of dirs) {
    const path = join(dir, program)
    try {
      await access(path, constants.X_OK)
      if ((await stat(path)).isFile()) return true
    } catch {
      // 不可访问或已失效的入口不是证据，继续检查其他位置。
    }
  }
  return false
}

export async function supplementDependencies(snapshot, { query = installedPackages, root = '/', home = homedir(), env = process.env } = {}) {
  // 系统用户总线、cgroup 和 Electron 不经软件包推断，原生 available 也不降级。
  const result = { ...snapshot }
  const pending = Object.keys(components).filter(key => Object.hasOwn(snapshot, key) && snapshot[key] !== 'available')
  if (!pending.length) return result
  // 查询失败仍可收集文件证据；缺乏证据时保留原生状态。
  const packages = await query().catch(() => undefined)
  const dirs = programDirectories(root, home, env)
  await Promise.all(pending.map(async key => {
    const { aliases, program } = components[key]
    if (aliases.some(name => packages?.has(name)) || (program && await hasProgram(program, dirs))) result[key] = 'present'
  }))
  return result
}
