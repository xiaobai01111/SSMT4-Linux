import { expect, vi } from 'vitest'
import SettingsView from '@/views/SettingsView.vue'
import { parseProfile, profileDefaults } from '@/features/games/profile'
import { mountSurface } from '../support/mount'
import { at, desktopMigoto, mixed, waves } from './fixtures'

// 用真实档案解析器检查发送给宿主的模式，错误的枚举或丢失的启动字段都应导致断言失败。
export function checkedMode(payload: string) {
  return parseProfile(payload, profileDefaults(waves.gameId, waves.gameName)).launch.migotoMode
}

export async function openManager(section: string, initial = mixed, launch: { migotoMode?: string, migotoEnabled: boolean, forceRenderer?: boolean } = { migotoMode: 'dx11', migotoEnabled: false }) {
  const migoto = desktopMigoto(initial)
  // 保留不属于导入器的字段，核实局部保存不会用默认档案替换已有配置。
  const record = { launch, custom: 'keep' }
  const read = vi.fn().mockResolvedValue({ value: record })
  const save = vi.fn().mockImplementation(async (_game, json) => {
    // 宿主保留档案里的自定义字段，仅发布本次选择。
    const update = JSON.parse(json)
    Object.assign(record.launch, update.launch)
    return { value: { profile: record, conflict: false } }
  })
  const loaderCheck = vi.fn().mockResolvedValue({ value: { ready: true, checks: [] } })
  // 走设置页的真实异步加载器，覆盖切换同一页面的游戏和管理器时的参数更新。
  const { root, router } = await mountSurface(SettingsView, {
    path: '/settings?section=' + section, globals: { ssmt4Desktop: { modManagement: migoto, gameProfiles: { read, patch: save, loaderCheck } } },
  })
  await vi.waitFor(() => expect(migoto.read).toHaveBeenCalledOnce())
  return { root, router, migoto, read, save, loaderCheck, page: at(root, '.settings__content') }
}

export function managerLabels(page: ParentNode) {
  return [...page.querySelectorAll('.manager-sidebar a')].map(link => link.textContent?.trim())
}
