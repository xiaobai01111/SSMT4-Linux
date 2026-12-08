import assert from 'node:assert/strict'
import { link, mkdir, readFile, readlink, realpath, rm, stat, symlink, writeFile } from 'node:fs/promises'
import { basename, dirname, join } from 'node:path'
import test from 'node:test'
import { prepareDx11Ini } from '../../library/game-runtime/migoto-ini.mjs'
import { migotoPaths } from '../../library/game-runtime/migoto-layout.mjs'
import { assertMissing, fixtureFile, fixtureIo, fixtureWorkspace } from './game-runtime-files.mjs'

// 刻意混用开关状态以捕获倒置的 show_warnings 及非布尔的 hunting 值。
const options = { delay: 750, callLogging: true, debugLogging: false, silentWarnings: true, hunting: true, exportShaders: true }
const upstream = '[Loader]\ntarget = original.exe\nloader = upstream.exe\n'
const trigger = '  CheckTextureOverride = ps-t0\n'

const putIni = (path, content) => fixtureFile(path, content, 0o666)

async function fixture(t, content = upstream) {
  const root = await fixtureIo(realpath, await fixtureWorkspace(t, 'ssmt4-ini-'))
  const paths = migotoPaths(root, '42')
  await fixtureIo(mkdir, paths.game, { recursive: true })
  await putIni(paths.ini, content)
  // Linux 路径只用于选取登记的 EXE 名称；不打开或执行游戏。
  const executable = join(root, 'publisher', '甲 Game.exe')
  let launches = 0
  const run = async overrides => {
    const output = join(root, `session-${++launches}.ini`)
    await prepareDx11Ini({ paths, output, options, executable, importer: 'wwmi', ...overrides })
    return output
  }
  return { root, paths, run }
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
  const { paths, run } = await fixture(t, source)
  const identity = await fixtureIo(stat, paths.ini, { bigint: true })
  const initial = await run()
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
  assert.equal(await fixtureIo(readFile, initial, 'utf8'), first)
  const noResolution = await run({ resolution: { width: 2560 } })
  assert.equal(await fixtureIo(readFile, noResolution, 'utf8'), first)
  const repeated = await fixtureIo(stat, paths.ini, { bigint: true })
  // 多次会话均保留安装模板的内容、inode 与时间。
  assert.equal(repeated.ino, identity.ino)
  assert.equal(repeated.mtimeNs, identity.mtimeNs)
  assert.equal(await fixtureIo(readFile, paths.ini, 'utf8'), source)

  const rendered = await run({ resolution: { width: 2560, height: 1440 }, options: { delay: 0, forceRendering: true, debugLogging: true } })
  const active = await fixtureIo(readFile, rendered, 'utf8')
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
    const { paths, run } = await fixture(t, original)
    const output = await run({ importer: 'efmi' })
    const tail = ['[Logging]', 'calls = 1', 'debug = 0', 'show_warnings = 0', '[Hunting]',
      'marking_actions = clipboard hlsl asm regex', 'hunting = 2', '[System]', 'dll_initialization_delay = 750', ''].join('\r\n')
    // 以原始字节比较，解码后的字符串不能检验 BOM 和字节序。
    const expected = encode(source.replace('Target=old.exe', 'Target = 甲 Game.exe') + tail)
    assert.deepEqual(await fixtureIo(readFile, output), expected)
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
    join(paths.mods, 'DISABLED_Test', 'Nested', 'd3dx.ini'), join(paths.mods, '.Mod', 'd3dx.ini'),
    join(paths.disabledMods, 'd3dx.ini'), join(paths.shaders, 'plain.ini'), join(paths.game, 'GameBody', 'd3dx.ini'),
    join(root, 'outside', 'd3dx.ini'),
  ].map(path => putIni(path, trigger)))
  // 非文件型链接不能作为遍历入口；链接目标从未被修改。
  await fixtureIo(symlink, join(root, 'outside'), join(paths.mods, 'Link'))
  await run()
  const changed = source.replace('\tCHECKTEXTUREOVERRIDE', '; \tCHECKTEXTUREOVERRIDE').replace('   CheckTextureOverride', ';    CheckTextureOverride')
  const expectedBytes = Buffer.from(`\uFEFF${changed}`, 'utf16le')
  assert.deepEqual(await fixtureIo(readFile, main), expectedBytes)
  for (const file of [oldOverride, secondSection]) assert.equal(await fixtureIo(readFile, file, 'utf8'), `; ${trigger}`)
  for (const [file, expected] of [[rogueMod, 'mod rogue'], [rogueShader, 'shader rogue']]) {
    await assertMissing(file, readFile)
    assert.equal(await fixtureIo(readFile, join(dirname(file), `DISABLED_${basename(file)}`), 'utf8'), expected)
  }
  // 第二次启动不重复注释，也不要求清理上次生成的 DISABLED 文件。
  await run()
  assert.deepEqual(await fixtureIo(readFile, main), expectedBytes)
  for (const file of untouched) assert.equal(await fixtureIo(readFile, file, 'utf8'), trigger)
})

test('现有禁用副本（含大小写差异）不被覆盖，EFMI 仍更新基础 INI', async t => {
  const { paths, run } = await fixture(t)
  const mod = await putIni(join(paths.mods, 'd3dx.ini'), 'active')
  const conflict = await putIni(join(paths.mods, 'disabled_D3DX.INI'), 'previous')
  // ShaderFixes 也放入真正的冲突候选，才能测到 EFMI 完全跳过扫描。
  const shader = await putIni(join(paths.shaders, 'd3dx.ini'), 'shader')
  await assert.rejects(run(), /禁用路径冲突.*不会覆盖/)
  const output = await run({ importer: 'efmi' })
  assert.match(await fixtureIo(readFile, output, 'utf8'), /^target = 甲 Game\.exe$/m)
  assert.equal(await fixtureIo(readFile, mod, 'utf8'), 'active')
  assert.equal(await fixtureIo(readFile, conflict, 'utf8'), 'previous')
  assert.equal(await fixtureIo(readFile, shader, 'utf8'), 'shader')
  // 悬空链接依然占用名称，绝不能将新的禁用副本放上去。
  await fixtureIo(rm, conflict)
  await fixtureIo(symlink, 'missing', conflict)
  await assert.rejects(run(), /禁用路径冲突.*不会覆盖/)
  assert.equal(await fixtureIo(readlink, conflict), 'missing')
  assert.equal(await fixtureIo(readFile, mod, 'utf8'), 'active')
})

test('拒绝用链接把导入器或启用 Mod 的写入转向其它位置', async t => {
  const { root, paths, run } = await fixture(t)
  const original = upstream + trigger
  // 各种链接指向同一份外部 INI，最后用完整内容检查越界写入。
  const outside = await putIni(join(root, 'other-task', 'actual.ini'), original)
  const mod = join(paths.mods, 'active.ini')
  await fixtureIo(mkdir, paths.mods)
  await fixtureIo(symlink, outside, mod)
  await assert.rejects(run(), /INI 路径冲突.*active\.ini/)
  await fixtureIo(rm, mod)
  // 现存硬链接叶子和符号链接一样，不能作为启用配置写入。
  await fixtureIo(link, outside, mod)
  await assert.rejects(run(), /INI 路径冲突.*active\.ini/)
  await fixtureIo(rm, mod)
  await fixtureIo(rm, paths.ini)
  await fixtureIo(link, outside, paths.ini)
  await assert.rejects(run(), /INI 路径冲突.*d3dx\.ini/)
  await fixtureIo(rm, paths.ini)
  await fixtureIo(symlink, outside, paths.ini)
  await assert.rejects(run(), /INI 路径冲突.*d3dx\.ini/)
  assert.equal(await fixtureIo(readFile, outside, 'utf8'), original)
})

test('拒绝受管根目录链接和不可解码的模板，不修改原文件', async t => {
  const { root, paths, run } = await fixture(t)
  // 链接目标是有效底包，拒绝必须来自路径校验而不是解析失败。
  const external = await putIni(join(root, 'external', 'd3dx.ini'), upstream)
  await fixtureIo(symlink, dirname(external), paths.mods)
  await assert.rejects(run(), /INI 路径冲突.*\/Mod/)
  assert.equal(await fixtureIo(readFile, external, 'utf8'), upstream)
  // 输入包含无效 UTF-8，而不是仅含未识别的 INI 键。
  const invalid = Buffer.from([0xff, 0xc3, 0x28])
  await fixtureIo(writeFile, paths.ini, invalid)
  await assert.rejects(run({ importer: 'efmi' }), /无法按原编码读取/)
  assert.deepEqual(await fixtureIo(readFile, paths.ini), invalid)
})
