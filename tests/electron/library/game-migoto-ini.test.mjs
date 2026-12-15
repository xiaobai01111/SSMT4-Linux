import assert from 'node:assert/strict'
import { link, mkdir, readFile, readlink, realpath, rm, stat, symlink, writeFile } from 'node:fs/promises'
import { basename, dirname, join } from 'node:path'
import test from 'node:test'
import { migotoPaths } from '../fixtures/migoto-layout.mjs'
import { runtimeQuery } from '../fixtures/native.mjs'
import { assertMissing, fixtureFile, fixtureIo, fixtureWorkspace } from './game-runtime-files.mjs'

// 刻意混用开关状态以捕获倒置的 show_warnings 及非布尔的 hunting 值。
const options = { delay: 750, callLogging: true, debugLogging: false, silentWarnings: true, hunting: true, exportShaders: true }
const upstream = '[Loader]\ntarget = original.exe\nloader = upstream.exe\n'
const trigger = '  CheckTextureOverride = ps-t0\n'

const putIni = (path, content) => fixtureFile(path, content, 0o666)

// 内容相同不能证明只读，原地改写和同名替换还会改变时间或 inode。
async function identity(file) {
  const { dev, ino, mtimeNs, ctimeNs } = await fixtureIo(stat, file, { bigint: true })
  return { dev, ino, mtimeNs, ctimeNs }
}

async function fixture(t, content = upstream) {
  const root = await fixtureIo(realpath, await fixtureWorkspace(t, 'ssmt4-ini-'))
  const paths = migotoPaths(root, '42')
  await fixtureIo(mkdir, paths.game, { recursive: true })
  await putIni(paths.ini, content)
  // Linux 路径只用于选取登记的 EXE 名称；不打开或执行游戏。
  const executable = join(root, 'publisher', '甲 Game.exe')
  // 与真实启动共用宿主的只读查询，不能经此入口发布文件。
  const run = overrides => runtimeQuery('dx11-ini', { dataDir: root, taskId: basename(paths.task), options, executable, ...overrides })
  // 查询返回字节串，保留 BOM 和换行，只有纯 UTF-8 用例才转成文本。
  const session = overrides => Buffer.from(run(overrides).content, 'base64')
  return { root, paths, run, session }
}

test('只编辑首个同名节和键；未实测分辨率或启用渲染时保留底包值', async t => {
  const source = `[LoAdEr] ; 底包标题
 TaRgEt = original.exe
TARGET = later.exe
\tLoAdEr\t=\tssmt4-bridge.exe
custom = keep=equality ; 原样保留

[loader]
target = other-section.exe

[System]
screen_height = 1080
proxy_d3d11 = keep.dll

[Rendering]
texture_hash = 3
track_texture_updates = 4
`
  const { paths, session } = await fixture(t, source)
  const original = await identity(paths.ini)
  // 未管理的值、重复节、不同大小写的重复键必须保留原行。
  const first = `${source.replace(' TaRgEt = original.exe', 'TaRgEt = 甲 Game.exe')
    .replace('keep.dll\n\n[Rendering]', 'keep.dll\n\ndll_initialization_delay = 750\n[Rendering]')}[Logging]
calls = 1
debug = 0
show_warnings = 0
[Hunting]
marking_actions = clipboard hlsl asm regex
hunting = 2
`
  // 比较完整文本，避免只查到某个同名有效键便误判覆盖成功。
  assert.equal(session().toString(), first)
  const noResolution = session({ resolution: { width: 2560 } })
  assert.equal(noResolution.toString(), first)
  // 多次会话均保留安装模板的内容、inode 与时间。
  assert.deepEqual(await identity(paths.ini), original)
  assert.equal(await fixtureIo(readFile, paths.ini, 'utf8'), source)

  const rendered = session({ resolution: { width: 2560, height: 1440 }, options: { delay: 0, forceRendering: true, debugLogging: true } })
  const active = rendered.toString()
  assert.match(active, /screen_height = 1440\nproxy_d3d11 = keep\.dll\n\ndll_initialization_delay = 0\nscreen_width = 2560/)
  assert.match(active, /\[Rendering\]\ntexture_hash = 1\ntrack_texture_updates = 1/)
  assert.match(active, /\[Logging\]\ncalls = 0\ndebug = 1\nshow_warnings = 1/)
  assert.match(active, /\[Hunting\]\nmarking_actions = clipboard\nhunting = 0/)
})

for (const encoding of ['utf8', 'utf16le', 'utf16be']) {
  test(`保留 ${encoding} BOM、原换行和下游不认识的文本`, async t => {
    const encode = text => {
      const bytes = Buffer.from(text, encoding === 'utf8' ? encoding : 'utf16le')
      return encoding === 'utf16be' ? bytes.swap16() : bytes
    }
    const source = '\uFEFF[Loader]\r\nTarget=old.exe\r\nloader = ssmt4-bridge.exe\r\n; 注释\r\nextra = 保留 ; untouched\r\n'
    const original = encode(source)
    const { paths, session } = await fixture(t, original)
    const output = session({ optimizeDx11Ini: false })
    const tail = ['[Logging]', 'calls = 1', 'debug = 0', 'show_warnings = 0', '[Hunting]',
      'marking_actions = clipboard hlsl asm regex', 'hunting = 2', '[System]', 'dll_initialization_delay = 750', ''].join('\r\n')
    // 以原始字节比较，解码后的字符串不能检验 BOM 和字节序。
    const expected = encode(source.replace('Target=old.exe', 'Target = 甲 Game.exe') + tail)
    assert.deepEqual(output, expected)
    assert.deepEqual(await fixtureIo(readFile, paths.ini), original, `${encoding} 安装模板在准备会话后必须逐字节保持原样`)
  })
}

test('只处理启用的 Mod 和 ShaderFixes，保留排除项、关闭项和外部链接', async t => {
  // 同拼写最后一次赋值生效；同名节则只读取第一节。
  const { root, paths, run } = await fixture(t, `${upstream}[Include]
exclude_recursive = Changed*
exclude_recursive = Ignore?.ini; FilteredPack
EXCLUDE_RECURSIVE = AlsoIgnore.ini
[include]
exclude_recursive = SecondSection.ini
`)
  const source = '; 已注释\r\n[TextureOverrideExample]\r\n\tCHECKTEXTUREOVERRIDE = ps-t0\r\n   CheckTextureOverride_suffix = custom\r\n'
  // 真实 Mod 可以混用 BOM 编码；前缀相同而键名不同的触发器也按旧规则注释。
  const main = await putIni(join(paths.mods, 'Active', 'normal.INI'), Buffer.from(`\uFEFF${source}`, 'utf16le'))
  const oldOverride = await putIni(join(paths.mods, 'Changed.ini'), trigger)
  const secondSection = await putIni(join(paths.mods, 'SecondSection.ini'), trigger)
  const rogueMod = await putIni(join(paths.mods, 'Active', 'D3DX.INI'), 'mod rogue')
  const rogueShader = await putIni(join(paths.shaders, 'FilteredPack', 'd3dx.ini'), 'shader rogue')
  const untouched = await Promise.all([
    join(paths.mods, 'Ignore9.ini'), join(paths.mods, 'AlsoIgnore.ini'), join(paths.mods, 'FilteredPack', 'file.ini'),
    // 磁盘上的禁用树和游戏本身不是优化范围。
    join(paths.mods, 'DISABLED_Test', 'Nested', 'd3dx.ini'), join(paths.mods, 'Stray.disable', 'd3dx.ini'),
    join(paths.disabledMods, 'Skin.disable', 'Nested', 'user.ini'), join(paths.game, 'Mod/DX12/Mods/Other/other.ini'),
    join(paths.game, 'Mod/.config/config.ini'), join(paths.game, 'Mod/loose.ini'),
    join(paths.disabledMods, 'd3dx.ini'), join(paths.shaders, 'plain.ini'), join(paths.game, 'GameBody', 'd3dx.ini'),
    join(root, 'outside', 'd3dx.ini'),
  ].map(path => putIni(path, trigger)))
  // 非文件型链接不能作为遍历入口；链接目标从未被修改。
  await fixtureIo(symlink, join(root, 'outside'), join(paths.mods, 'Link'))
  const { edits } = run({ optimizeDx11Ini: true })
  // 对照完整计划检查遗漏和越界，不依赖目录枚举的先后顺序。
  const selected = edits.map(edit => join(edit.directory, edit.name)).sort()
  assert.deepEqual(selected, [main, oldOverride, secondSection, rogueMod, rogueShader].sort())
  assert.deepEqual(await fixtureIo(readFile, main), Buffer.from(`\uFEFF${source}`, 'utf16le'))
  for (const file of [oldOverride, secondSection]) assert.equal(await fixtureIo(readFile, file, 'utf8'), trigger)
  for (const [file, expected] of [[rogueMod, 'mod rogue'], [rogueShader, 'shader rogue']]) {
    assert.equal(await fixtureIo(readFile, file, 'utf8'), expected)
    await assertMissing(join(dirname(file), `DISABLED_${basename(file)}`))
  }
  for (const file of untouched) assert.equal(await fixtureIo(readFile, file, 'utf8'), trigger)
})

test('宿主生成优化计划时只读取原件，按 UTF-16BE 字节位置标记触发器', async t => {
  const { paths, run } = await fixture(t)
  // 非 BMP 字符占两个 UTF-16 编码单元，行尾还混用了 CRLF 和 LF。
  const header = '\uFEFF; 角色 \u{20BB7}\r\n'
  const encode = value => Buffer.from(value, 'utf16le').swap16()
  const bytes = encode(header + trigger + trigger)
  const mod = await putIni(join(paths.mods, 'Active', 'test.ini'), bytes)
  const shader = await putIni(join(paths.shaders, 'D3DX.INI'), 'shader')
  const files = [paths.ini, mod, shader]
  const initial = await Promise.all(files.map(identity))
  const { content, edits } = run({ optimizeDx11Ini: true })
  assert.match(Buffer.from(content, 'base64').toString('utf8'), /^target = 甲 Game\.exe$/m)
  assert.equal(edits.length, 2)
  assert.deepEqual(await Promise.all(files.map(identity)), initial)
  assert.deepEqual(await fixtureIo(readFile, mod), bytes)
  assert.equal(await fixtureIo(readFile, shader, 'utf8'), 'shader')
  await assertMissing(join(paths.shaders, 'DISABLED_D3DX.INI'))
  // 第二处偏移应指向未经任何插入的原始数据。
  const comments = edits.find(edit => edit.name === basename(mod))
  const start = encode(header).length
  const line = encode(trigger).length
  const prefix = encode('; ')
  assert.deepEqual(comments.offsets, [start, start + line])
  assert.deepEqual(Buffer.from(comments.bytes, 'base64'), prefix)
  assert.equal(edits.find(edit => edit.name === basename(shader)).destination, 'DISABLED_D3DX.INI')
})

test('后检查的 ShaderFixes 冲突时不发布先前收集的 Mods 变更', async t => {
  const { paths, run } = await fixture(t)
  const active = await putIni(join(paths.mods, 'active.ini'), trigger)
  const rogue = await putIni(join(paths.mods, 'd3dx.ini'), 'original')
  // 先证实两类操作都已入选，再在 ShaderFixes 制造大小写冲突。
  assert.equal(run({ optimizeDx11Ini: true }).edits.length, 2)
  const initial = await Promise.all([identity(active), identity(rogue)])
  const shader = await putIni(join(paths.shaders, 'D3DX.INI'), 'shader')
  const existing = await putIni(join(paths.shaders, 'disabled_d3dx.ini'), 'user')
  assert.throws(() => run({ optimizeDx11Ini: true }), /禁用路径冲突.*ShaderFixes/)
  assert.deepEqual(await Promise.all([identity(active), identity(rogue)]), initial)
  for (const [file, expected] of [[active, trigger], [rogue, 'original'], [shader, 'shader'], [existing, 'user']]) {
    assert.equal(await fixtureIo(readFile, file, 'utf8'), expected)
  }
  await assertMissing(join(paths.mods, 'DISABLED_d3dx.ini'))
})

test('关闭或未声明优化时保留用户文件的字节、身份和名称，仍生成独立会话配置', async t => {
  const { paths, run } = await fixture(t)
  const files = [join(paths.mods, 'Example', 'test.ini'), join(paths.mods, 'Example', 'd3dx.ini'), join(paths.shaders, 'Example', 'd3dx.ini')]
  const source = Buffer.from(`[TextureOverrideExample]\n${trigger}`)
  for (const file of files) await putIni(file, source)
  const initial = await Promise.all(files.map(identity))
  // 只读查询不得将字符串或数字当作授权生成变更计划。
  for (const policy of [{}, { optimizeDx11Ini: false }, { optimizeDx11Ini: 'true' }, { optimizeDx11Ini: 1 }]) {
    const { content, edits } = run(policy)
    assert.deepEqual(edits, [])
    const session = Buffer.from(content, 'base64').toString()
    assert.match(session, /target = 甲 Game\.exe\nloader = ssmt4-bridge\.exe/)
    assert.match(session, /dll_initialization_delay = 750/)
    assert.equal(await fixtureIo(readFile, paths.ini, 'utf8'), upstream)
    assert.deepEqual(await Promise.all(files.map(identity)), initial)
    for (const file of files) {
      assert.deepEqual(await fixtureIo(readFile, file), source)
      await assertMissing(join(dirname(file), `DISABLED_${basename(file)}`))
    }
  }
})

test('现有禁用副本（含大小写差异）不被覆盖，关闭优化仍更新会话 INI', async t => {
  const { paths, run, session } = await fixture(t)
  const mod = await putIni(join(paths.mods, 'd3dx.ini'), 'active')
  const conflict = await putIni(join(paths.mods, 'disabled_D3DX.INI'), 'previous')
  // ShaderFixes 也放入真正的冲突候选，验证关闭时两个目录都跳过扫描。
  const shader = await putIni(join(paths.shaders, 'd3dx.ini'), 'shader')
  assert.throws(() => run({ optimizeDx11Ini: true }), /禁用路径冲突.*不会覆盖/)
  const output = session({ optimizeDx11Ini: false })
  assert.match(output.toString(), /^target = 甲 Game\.exe$/m)
  assert.equal(await fixtureIo(readFile, mod, 'utf8'), 'active')
  assert.equal(await fixtureIo(readFile, conflict, 'utf8'), 'previous')
  assert.equal(await fixtureIo(readFile, shader, 'utf8'), 'shader')
  // 悬空链接依然占用名称，绝不能将新的禁用副本放上去。
  await fixtureIo(rm, conflict)
  await fixtureIo(symlink, 'missing', conflict)
  assert.throws(() => run({ optimizeDx11Ini: true }), /禁用路径冲突.*不会覆盖/)
  assert.equal(await fixtureIo(readlink, conflict), 'missing')
  assert.equal(await fixtureIo(readFile, mod, 'utf8'), 'active')
  // 同目录中只有大小写不同的两个源文件也不能互相覆盖。
  await fixtureIo(rm, conflict)
  const duplicate = await putIni(join(paths.mods, 'D3DX.INI'), 'second')
  assert.throws(() => run({ optimizeDx11Ini: true }), /禁用路径冲突.*不会覆盖/)
  assert.equal(await fixtureIo(readFile, mod, 'utf8'), 'active')
  assert.equal(await fixtureIo(readFile, duplicate, 'utf8'), 'second')
})

test('拒绝用链接把导入器或启用 Mod 的写入转向其它位置', async t => {
  const { root, paths, run } = await fixture(t)
  const original = upstream + trigger
  // 各种链接指向同一份外部 INI，最后用完整内容检查越界写入。
  const outside = await putIni(join(root, 'other-task', 'actual.ini'), original)
  const mod = join(paths.mods, 'active.ini')
  await fixtureIo(mkdir, paths.mods, { recursive: true })
  await fixtureIo(symlink, outside, mod)
  assert.throws(() => run({ optimizeDx11Ini: true }), /INI 路径冲突.*active\.ini/)
  await fixtureIo(rm, mod)
  // 现存硬链接叶子和符号链接一样，不能作为启用配置写入。
  await fixtureIo(link, outside, mod)
  assert.throws(() => run({ optimizeDx11Ini: true }), /INI 路径冲突.*active\.ini/)
  await fixtureIo(rm, mod)
  await fixtureIo(rm, paths.ini)
  await fixtureIo(link, outside, paths.ini)
  assert.throws(() => run({ optimizeDx11Ini: true }), /INI 路径冲突.*d3dx\.ini/)
  assert.throws(() => run({ optimizeDx11Ini: false }), /INI 路径冲突.*d3dx\.ini/)
  await fixtureIo(rm, paths.ini)
  await fixtureIo(symlink, outside, paths.ini)
  assert.throws(() => run({ optimizeDx11Ini: true }), /INI 路径冲突.*d3dx\.ini/)
  assert.equal(await fixtureIo(readFile, outside, 'utf8'), original)
})

test('拒绝受管根目录链接和不可解码的模板，不修改原文件', async t => {
  const { root, paths, run, session } = await fixture(t)
  // 链接目标是有效底包，拒绝必须来自路径校验而不是解析失败。
  const external = await putIni(join(root, 'external', 'd3dx.ini'), upstream)
  await fixtureIo(mkdir, dirname(paths.mods), { recursive: true })
  await fixtureIo(symlink, dirname(external), paths.mods)
  assert.throws(() => run({ optimizeDx11Ini: true }), /INI 路径冲突.*\/Mod/)
  // 同一受管目录链接在关闭优化时不应被打开或遍历。
  for (const policy of [{}, { optimizeDx11Ini: false }]) {
    assert.match(session(policy).toString(), /loader = ssmt4-bridge\.exe/)
  }
  assert.equal(await fixtureIo(readFile, external, 'utf8'), upstream)
  // 输入包含无效 UTF-8，而不是仅含未识别的 INI 键。
  const invalid = Buffer.from([0xff, 0xc3, 0x28])
  await fixtureIo(writeFile, paths.ini, invalid)
  assert.throws(() => run({ optimizeDx11Ini: false }), /无法按原编码读取/)
  assert.deepEqual(await fixtureIo(readFile, paths.ini), invalid)
})
