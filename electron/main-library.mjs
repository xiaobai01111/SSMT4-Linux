import { dialog, shell } from 'electron'
import { bindGameMedia } from './library/game-media.mjs'
import { bindGameSettings } from './library/game-profiles.mjs'
import { bindHomeGames } from './library/home-games.mjs'
import { bindMigoto } from './library/migoto.mjs'
import { bindVersions } from './library/proton.mjs'
import { bindResourceCheck } from './library/resource-check.mjs'

// 加载页面之前注册全部库权限，确保首次 IPC 也经过窗口和来源校验。
export function bindDesktopLibrary(window, page, { root, writer, operations }) {
  const contents = window.webContents
  bindGameSettings(window, page, { dialog, root, writer, openPath: path => shell.openPath(path) })
  bindGameMedia(contents, page)
  bindHomeGames(contents, page, { root, log: operations('game_library') })
  bindMigoto(contents, page, {
    root, openPath: path => shell.openPath(path),
    chooseModSource: kind => dialog.showOpenDialog(window, kind === 'import'
      ? { properties: ['openDirectory'] }
      : { properties: ['openFile'], filters: [{ name: 'ZIP / 7z / RAR5', extensions: ['zip', '7z', 'rar'] }] }),
  })
  // 应用根用于定位助手与模板；活动来源由 Rust 按主数据目录解析。
  bindVersions(contents, page, {
    kind: 'proton', log: operations('proton'), root,
    choose: () => dialog.showOpenDialog(window, { properties: ['openDirectory'] }),
  })
  // 本地库操作按类别隔离，但下载与安装共用应用级宿主。
  for (const kind of ['dxvk', 'vkd3d']) {
    bindVersions(contents, page, { kind, log: operations(kind), root })
  }
  // 渲染器只送来源标识，实际配置文件由 Rust 解析后交给系统打开。
  bindResourceCheck(contents, page, { log: operations('resource_update'), root, openConfig: path => shell.openPath(path) })
}
