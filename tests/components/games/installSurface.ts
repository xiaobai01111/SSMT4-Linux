import { h } from 'vue'
import GameInstallSettings from '../../../src/components/games/install/GameInstallSettings.vue'
import { useGameInstallStatus } from '../../../src/composables/games/useGameInstallStatus'
import type { GamePathKind, GamePathReply } from '../../../src/desktop/bridge'
import { mountSurface } from '../support/mount'

// 保持安装页和真实父级一致：刷新只查询宿主，不把命令受理当成安装快照。
// 无桌面桥时保留网页预览，不给测试补一个总是可用的文件选择器。
export function mountInstall(downloads?: Record<string, unknown>, chooseGamePath?: (kind: GamePathKind) => Promise<GamePathReply>) {
  return mountSurface({ setup() {
    const { status, reading, readError, refresh } = useGameInstallStatus(() => 'atlas')
    return () => h(GameInstallSettings, { gameId: 'atlas', gameName: 'Atlas', status: status.value,
      reading: reading.value, readError: readError.value, refresh })
  } }, { globals: { ssmt4Desktop: downloads && { downloads, chooseGamePath } } })
}
