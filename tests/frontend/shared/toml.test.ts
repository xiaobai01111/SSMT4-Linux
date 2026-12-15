import assert from 'node:assert/strict'
import { chmod, copyFile, link, mkdir, mkdtemp, rename, rm, symlink, unlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { pathToFileURL } from 'node:url'
import { config, runtimeConfig } from '../../../src/shared/toml.ts'
import { runtimeDeclarations, windowRuntimeSnapshot } from '../../../src/shared/runtimeDeclarations.ts'

test('运行表单从同一份 TOML 读取，每次编辑使用独立的普通对象', () => {
  const readTemplate = () => runtimeConfig<typeof runtimeDeclarations.gameProfileDefaults>('gameProfileDefaults')
  // 测试直接从安装布局读取，与渲染器共享同一套字段。
  const draft = readTemplate()
  assert.deepEqual(draft, runtimeDeclarations.gameProfileDefaults)
  assert.equal(Object.getPrototypeOf(draft.launch), Object.prototype)
  draft.launch.env.push({ key: 'EXAMPLE', value: 'abc' })
  assert.deepEqual(readTemplate(), runtimeDeclarations.gameProfileDefaults)
  assert.notDeepEqual(draft, runtimeDeclarations.gameProfileDefaults)
  // 工具的外层表只负责承载数组，不改变传给表单的结构。
  assert.ok(Array.isArray(runtimeDeclarations.toolSettings))
  for (const loader of Object.values(runtimeDeclarations.loaders)) {
    assert.ok(loader.graphicsApi)
    assert.ok(loader.required.length)
    assert.equal(new Set(loader.required).size, loader.required.length)
  }
})

test('不从过期 JSON 或声明目录之外恢复缺少的配置', () => {
  // 错误需保留出问题的文件名，便于定位残缺的安装包。
  for (const file of ['resource/Runtime/loaders.json', 'src/shared/../shared/limits.toml', '/tmp/other.toml', 'resource/Runtime/missing.toml']) {
    assert.throws(() => config(file), error => error instanceof Error && error.message.includes(file))
  }
})

test('运行索引只解析登记的多层声明并拒绝路径别名与链接', async (t) => {
  // 独立安装布局允许直接破坏索引，避免接触工作树中的真实声明。
  const root = await mkdtemp(join(tmpdir(), 'ssmt4-runtime-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  const shared = join(root, 'src/shared')
  const base = join(root, 'resource/Runtime')
  const index = join(base, 'sources.toml')
  const file = join(base, 'group/data/form.toml')
  await mkdir(shared, { recursive: true })
  await mkdir(join(base, 'group/data'), { recursive: true })
  // 只复用依赖，读取器本身复制进临时目录，以该目录的安装布局定位资源。
  await symlink(join(import.meta.dirname, '../../../node_modules'), join(root, 'node_modules'))
  await copyFile(join(import.meta.dirname, '../../../src/shared/toml.ts'), join(shared, 'toml.ts'))
  const reader: typeof import('../../../src/shared/toml.ts') = await import(pathToFileURL(join(shared, 'toml.ts')).href)
  const lookup = () => reader.runtimeConfig('demo')
  // 缺少索引与索引列出的文件缺失是两种故障，都不能被同名旧文件掩盖。
  await writeFile(join(base, 'demo.toml'), 'old = true')
  assert.throws(lookup, /恢复资源.*Runtime\/sources\.toml/)
  const manifest = '[modules]\ndemo = "group/data/form.toml"\n'
  await writeFile(index, manifest)
  assert.throws(lookup, /恢复资源/)
  await writeFile(file, 'enabled = true')
  // 同一份索引内，未请求的声明也要先拒绝重复路径、大小写别名和非法类型。
  for (const invalid of ['demo="a/b.toml"', 'DEMO="a/b.toml"', 'other="GROUP/data/form.toml"', 'other="group/data/form.toml"',
    'other="/tmp/data.toml"', 'other="../outside.toml"', 'other="flat.toml"', 'other="group//file.toml"', 'other="./demo.toml"',
    'other=true', 'constructor="a/b.toml"', '[other]']) {
    await writeFile(index, manifest + invalid)
    assert.throws(lookup, /恢复资源/)
  }
  await writeFile(index, manifest)
  for (const version of ['false', '2', '"1.00.1"', '"1.1"', '"1.0.0-rc.1"', '"18446744073709551616.0.0"']) {
    await writeFile(index, `version = ${version}\n${manifest}`)
    assert.throws(lookup, /version/)
  }
  // 旧安装仍能读取。带版本的运行索引保留原始字符串，不丢失大整数精度。
  await writeFile(index, manifest)
  assert.match(reader.runtimeBuildData(), /"demo":\{"enabled":true\}/)
  await writeFile(index, `version = "1.10.9007199254740993"\n${manifest}`)
  assert.match(reader.runtimeBuildData(), /"version":"1\.10\.9007199254740993"/)
  // 文件和父目录的链接都指向树内的真实数据，仍不能通过。
  const saved = join(base, 'original')
  // 权限位只读的索引仍在可写挂载，不能让开发工具误认成包管理器的只读部署。
  await chmod(index, 0o444)
  await link(index, saved)
  assert.throws(() => reader.runtimeBuildData(), /Runtime\/sources\.toml.*独立普通文件/)
  await unlink(saved)
  await rename(file, saved)
  for (const create of [symlink, link]) {
    await create(saved, file)
    assert.throws(lookup, /恢复资源/)
    await unlink(file)
  }
  await rename(saved, file)
  // 改动祖先目录后终端的文件仍是独立普通文件，单查文件本身无法识别这种链接。
  await rename(join(base, 'group'), saved)
  await symlink(saved, join(base, 'group'))
  assert.throws(lookup, /恢复资源/)
  await unlink(join(base, 'group'))
  await rename(saved, join(base, 'group'))
  // 修复索引和目录后可直接读取新声明，先前失败不应污染进程内缓存。
  assert.deepEqual(lookup(), { enabled: true })
  assert.throws(() => reader.runtimeConfig('missing'), /恢复资源/)
})


test('桌面渲染器优先使用宿主快照，网页预览仍可使用构建快照', async () => {
  const app = globalThis as typeof globalThis & {
    __SSMT4_RUNTIME__?: ReturnType<typeof windowRuntimeSnapshot>
    ssmt4Desktop?: { runtimeSnapshot: () => ReturnType<typeof windowRuntimeSnapshot> | null }
  }
  const built = windowRuntimeSnapshot()
  const active = { ...built, data: { ...built.data, componentLibraries: { version: 2, libraries: [] } } }
  const freshReader = async (mode: string): Promise<typeof import('../../../src/shared/toml.ts')> => {
    const moduleUrl = new URL('../../../src/shared/toml.ts', import.meta.url)
    moduleUrl.search = mode
    return import(moduleUrl.href)
  }
  try {
    app.__SSMT4_RUNTIME__ = built
    app.ssmt4Desktop = { runtimeSnapshot: () => active }
    const desktop = await freshReader('desktop-runtime')
    assert.deepEqual(desktop.runtimeConfig('componentLibraries'), active.data.componentLibraries)
    assert.ok(!Object.hasOwn(desktop.runtimeSnapshot().data, 'hostGraphicsDiagnostics'))
    app.ssmt4Desktop = { runtimeSnapshot: () => null }
    const unavailable = await freshReader('desktop-runtime-unavailable')
    assert.throws(() => unavailable.runtimeConfig('componentLibraries'), /宿主没有交付/)
    delete app.ssmt4Desktop
    const browser = await freshReader('browser-runtime')
    assert.deepEqual(browser.runtimeConfig('componentLibraries'), built.data.componentLibraries)
  } finally {
    delete app.__SSMT4_RUNTIME__
    delete app.ssmt4Desktop
  }
})
