import type { GameModSummary, LocalModEntry, RemoteModEntry } from './model.ts'

const defaultRepo = 'SpectrumQT/XXMI-Launcher'

/** 解析当前游戏的 GitHub 导入器网页地址；未配置导入器时回退到 XXMI 主仓库。 */
function importerWebsite(selectedEntry?: GameModSummary): { repo: string, release: string } {
  const slug = selectedEntry?.importer?.repo
  const base = slug ? `https://github.com/${slug}` : `https://github.com/${defaultRepo}`
  return { repo: base, release: `${base}/releases` }
}

/** 构造已启用（Mod）目录中的示例本地条目。 */
function previewEnabledEntries(scope: string): LocalModEntry[] {
  // 目录结构与桌面端 `local_mods.rs` 约定保持一致，启用条目放在 `Mod/`。
  return [
    {
      id: 'preview-local-hud',
      name: `${scope} Clean HUD Preset`,
      relativePath: 'Mod/CleanHUD',
      enabled: true,
      actionable: true,
      category: 'ui',
      author: 'SSMT Community',
      version: '1.4.2',
      updatedAt: '2026-11-18',
      size: 4_850_000,
    },
    {
      id: 'preview-local-shader',
      name: `${scope} Natural Lighting Shader`,
      relativePath: 'Mod/NaturalLighting',
      enabled: true,
      actionable: true,
      category: 'shader',
      author: 'ShaderLab',
      version: '2.1.0',
      updatedAt: '2026-11-22',
      size: 12_600_000,
    },
  ]
}

/** 构造已禁用（.Mod）和散装 INI 边界示例条目，用于展示不同操作约束。 */
function previewDisabledAndLooseEntries(scope: string): LocalModEntry[] {
  // 禁用条目放在 `.Mod/`；散装 INI 保留 `actionable: false` 以验证行按钮禁用提示。
  return [
    {
      id: 'preview-local-outfit',
      name: `${scope} Alternative Outfit`,
      relativePath: '.Mod/AlternativeOutfit',
      enabled: false,
      actionable: true,
      category: 'character',
      author: 'ModStudio',
      version: '1.0.5',
      updatedAt: '2026-11-10',
      size: 38_400_000,
    },
    {
      id: 'preview-local-loose',
      name: 'LooseEffectToggle.ini',
      relativePath: 'Mod/LooseEffectToggle.ini',
      enabled: true,
      actionable: false,
      updatedAt: '2026-11-04',
      size: 18_400,
    },
  ]
}

/**
 * 构造本地 Mod 列表的界面样式预览条目，路径沿用 Mod（启用）与 .Mod（禁用）目录规则。
 * 仅在列表为空且用户主动点击预览时使用，不影响磁盘文件与顶部统计数量。
 */
export function createPreviewLocalMods(selectedEntry?: GameModSummary): LocalModEntry[] {
  const scope = selectedEntry?.importer?.name ?? selectedEntry?.displayName ?? 'XXMI'
  return [...previewEnabledEntries(scope), ...previewDisabledAndLooseEntries(scope)]
}

/** 构造 GameBanana 来源的远程 Mod 示例条目，涵盖角色、UI 与着色器分类。 */
function previewGameBananaEntries(scope: string, game: string): RemoteModEntry[] {
  // 预设已下载、未下载与已安装三种状态，便于验证列表状态徽章与按钮禁用逻辑。
  return [
    {
      id: 'preview-gb-character',
      name: `${game} · ${scope} Custom Character Showcase`,
      summary: '社区示例条目：展示角色外观分类、已下载待安装状态与对应网页跳转。',
      author: 'GameBanana Creator',
      category: 'character',
      source: 'gamebanana',
      downloads: 18_420,
      likes: 1_560,
      updatedAt: '2026-11-25',
      version: 'v2.4.0',
      websiteUrl: 'https://gamebanana.com/mods',
      size: 42_800_000,
      downloaded: true,
      installed: false,
    },
    {
      id: 'preview-gb-ui',
      name: `${scope} Minimalist HUD & Quick Switcher`,
      summary: '精简战斗与大世界 UI 遮罩，提供紧凑快捷键提示与宽屏比例修正。',
      author: 'UI Craft',
      category: 'ui',
      source: 'gamebanana',
      downloads: 9_310,
      likes: 840,
      updatedAt: '2026-11-20',
      version: 'v1.8.1',
      websiteUrl: 'https://gamebanana.com/mods/cats',
      size: 6_120_000,
      downloaded: false,
      installed: false,
    },
    {
      id: 'preview-gb-shader',
      name: `${scope} Soft Bloom & Contrast Filter`,
      summary: '已安装示例条目：展示列表行完成状态徽章及对应社区主页入口。',
      author: 'ToneMap Dev',
      category: 'shader',
      source: 'gamebanana',
      downloads: 24_900,
      likes: 2_190,
      updatedAt: '2026-11-12',
      version: 'v3.0.2',
      websiteUrl: 'https://gamebanana.com/games',
      size: 15_400_000,
      downloaded: true,
      installed: true,
    },
  ]
}

/** 构造 GitHub 仓库来源的远程 Mod 示例条目，网站链接优先指向当前游戏导入器仓库。 */
function previewGitHubEntries(scope: string, selectedEntry?: GameModSummary): RemoteModEntry[] {
  const urls = importerWebsite(selectedEntry)
  // 若导入器已登记仓库地址，外链会直接指向其发布页与代码仓。
  return [
    {
      id: 'preview-gh-preset',
      name: `${scope} Community Ini & Shader Preset`,
      summary: '来自 GitHub 发行页的示例配置包，可直接测试跳转当前导入器仓库发布页。',
      author: selectedEntry?.importer?.repo.split('/')[0] ?? 'SpectrumQT',
      category: 'shader',
      source: 'github',
      downloads: 14_200,
      likes: 980,
      updatedAt: '2026-11-24',
      version: 'v1.3.0',
      websiteUrl: urls.release,
      size: 9_750_000,
      downloaded: false,
      installed: false,
    },
    {
      id: 'preview-gh-helper',
      name: `${scope} Keybind Overlay Extension`,
      summary: '面向手柄与键鼠切换的按键提示脚本包，包含 GitHub 仓库主页外链测试入口。',
      author: 'XXMI Contributors',
      category: 'ui',
      source: 'github',
      downloads: 7_640,
      likes: 615,
      updatedAt: '2026-11-15',
      version: 'v1.1.0',
      websiteUrl: urls.repo,
      size: 3_420_000,
      downloaded: true,
      installed: false,
    },
  ]
}

/**
 * 构造远程 Mod 列表的示例条目，供尚未接入在线源时预览列表交互与测试外链跳转。
 * 网站链接均使用 HTTPS 官方站点或当前游戏的导入器仓库地址。
 */
export function createPreviewRemoteCatalog(selectedEntry?: GameModSummary): RemoteModEntry[] {
  const scope = selectedEntry?.importer?.name ?? '3DMigoto'
  const game = selectedEntry?.displayName ?? scope
  return [
    ...previewGameBananaEntries(scope, game),
    ...previewGitHubEntries(scope, selectedEntry),
  ]
}
