import type { ModWorkspace } from './migoto'
import type { GameModSummary, LocalModEntry, ModPreferences } from './model.ts'
import { modPreferenceDefaults, parseModPreferences, workspaceLayouts as layouts } from './model.ts'

/** 构造已启用（Mods）目录中的示例本地条目。 */
function previewEnabledEntries(scope: string, mods: string): LocalModEntry[] {
  // 目录结构与桌面端 `local_mods.rs` 约定保持一致，启用条目放在 `Mods/`。
  return [
    {
      id: 'preview-local-hud',
      name: `${scope} Clean HUD Preset`,
      relativePath: `${mods}/CleanHUD`,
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
      relativePath: `${mods}/NaturalLighting`,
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

/** 构造已禁用（.Mods）和散装 INI 边界示例条目，用于展示不同操作约束。 */
function previewDisabledAndLooseEntries(scope: string, { mods, disabled }: typeof layouts[ModWorkspace]): LocalModEntry[] {
  // 禁用条目放在 `Mods/.Mods/`；散装 INI 保留 `actionable: false` 以验证行按钮禁用提示。
  return [
    {
      id: 'preview-local-outfit',
      name: `${scope} Alternative Outfit`,
      relativePath: `${disabled}/AlternativeOutfit.disable`,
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
      relativePath: `${mods}/LooseEffectToggle.ini`,
      enabled: true,
      actionable: false,
      updatedAt: '2026-11-04',
      size: 18_400,
    },
  ]
}

/**
 * 构造本地 Mod 列表的界面样式预览条目，路径沿用 Mods（启用）与 .Mods（禁用）目录规则。
 * 仅在列表为空且用户主动点击预览时使用，不影响磁盘文件与顶部统计数量。
 */
export function createPreviewLocalMods(selectedEntry?: GameModSummary, workspace?: ModWorkspace): LocalModEntry[] {
  const scope = selectedEntry?.importer?.name ?? selectedEntry?.displayName ?? 'Mod'
  // 纯界面示例没有真实写入目标。展示使用资源声明顺序，不能补写游戏分配。
  const layout = workspace ? layouts[workspace] : Object.values(layouts).sort((a, b) => a.order - b.order)[0]
  if (!layout) return []
  return [...previewEnabledEntries(scope, layout.mods), ...previewDisabledAndLooseEntries(scope, layout)]
}

const preferenceKey = 'ssmt4.mod-preferences.v1'

// 仅独立网页预览保留旧的部分偏好格式。读取异常、损坏和未设置必须分开处理。
export function readPreviewPreferences(storage: Pick<Storage, 'getItem'> = window.localStorage) {
  const text = storage.getItem(preferenceKey)
  if (text === null) return modPreferenceDefaults()
  const raw = JSON.parse(text)
  const prefs = parseModPreferences(raw)
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)
    || Object.entries(raw).some(([key, value]) => !Object.hasOwn(prefs, key) || prefs[key as keyof ModPreferences] !== value)) {
    throw new Error('BROWSER_STORAGE_INVALID')
  }
  return prefs
}

// 同步读取最新值再改动指定字段。显式重置会修改整份偏好，所以须核对全部字段。
export function savePreviewPreferences(expected: ModPreferences, patch?: Partial<ModPreferences>,
  storage: Pick<Storage, 'getItem' | 'setItem'> = window.localStorage) {
  const current = readPreviewPreferences(storage)
  const fields = Object.keys(patch ?? expected) as (keyof ModPreferences)[]
  if (fields.some(key => current[key] !== expected[key])) throw new Error('BROWSER_STORAGE_CHANGED')
  const next = patch ? { ...current, ...patch } : modPreferenceDefaults()
  const serialized = JSON.stringify(next)
  storage.setItem(preferenceKey, serialized)
  return next
}
