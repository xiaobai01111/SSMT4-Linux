// 依赖页和快照协议共用字段名。新增项目时无需在桥里维护第二份清单。
export const dependencyGroups = {
  required: { electron: 'Electron' },
  sessions: {
    systemdRun: 'systemd-run', systemctl: 'systemctl', systemdUser: 'systemd --user', cgroup: 'cgroup v2',
  },
  features: {
    libarchive: 'libarchive.so.13', bsdtar: 'bsdtar', getent: 'getent', umu: 'umu-run', vulkan: 'libvulkan.so.1',
    bwrap: 'bwrap', gamemode: 'gamemoderun', mangohud: 'mangohud', gamescope: 'gamescope', cp: '/usr/bin/cp',
  },
} as const

const keys = Object.values(dependencyGroups).flatMap(group => Object.keys(group))
const states = ['available', 'unavailable', 'unknown', 'present']

// 缺项与未知枚举代表协议不完整，不能显示上一轮的可用状态。
export function dependencySnapshot(value: Record<string, string>) {
  return !!value && Object.keys(value).length === keys.length
    && keys.every(key => Object.hasOwn(value, key) && states.includes(value[key]!))
}
