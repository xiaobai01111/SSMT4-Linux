import { execFile } from 'node:child_process'
import { access, constants, readFile, readdir } from 'node:fs/promises'
import { join } from 'node:path'
import { promisify } from 'node:util'

const execute = promisify(execFile)
const rpmMarkers = new Set(['rpmdb.sqlite', 'Packages', 'Packages.db'])
const rpmOptions = {
  timeout: 2500, killSignal: 'SIGKILL', maxBuffer: 1024 * 1024,
  // 不让用户环境改写 RPM 配置来源或动态链接行为。
  env: { HOME: '/', PATH: '/usr/bin:/bin', LC_ALL: 'C' },
}

async function debPackages(root) {
  // 第一列是用户的选择（包括 hold），末列才是磁盘状态；残留配置不算安装。
  const installed = /^Status:[ \t]+(?:unknown|install|hold|deinstall|purge)[ \t]+ok[ \t]+installed[ \t]*$/m
  const status = await readFile(join(root, 'var/lib/dpkg/status'), 'utf8').catch(() => '')
  const names = []
  for (const record of status.split(/\r?\n\r?\n/)) {
    const name = record.match(/^Package:[ \t]+([a-z0-9][a-z0-9+.-]+)[ \t]*$/m)?.[1]
    if (name && installed.test(record)) names.push(name)
  }
  return names
}

function entriesAt(directory) {
  // 不存在或不可读都不是卸载证据，也不应阻止其他数据库提供证据。
  return readdir(directory, { withFileTypes: true }).catch(() => [])
}

async function archPackages(root) {
  const entries = await entriesAt(join(root, 'var/lib/pacman/local'))
  if (!entries.some(entry => entry.name === 'ALPM_DB_VERSION' && entry.isFile())) return []
  // ALPM 用目录名登记本地包；名称可含连字符，最后两段才是版本和打包修订号。
  const entryName = /^([a-z0-9_+@][a-z0-9_.+@-]*)-[^-\s]+-[0-9]+(?:\.[0-9]+)?$/i
  return entries.filter(entry => entry.isDirectory()).flatMap(entry => entry.name.match(entryName)?.[1] ?? [])
}

async function rpmDatabase(root) {
  // 优先采用新式位置；旧发行版仍把数据库存放在 /var/lib/rpm。
  for (const location of ['usr/lib/sysimage/rpm', 'var/lib/rpm']) {
    const directory = join(root, location)
    const entries = await entriesAt(directory)
    if (entries.some(entry => rpmMarkers.has(entry.name) && entry.isFile())) return directory
  }
}

async function rpmProgram(root) {
  for (const location of ['usr/bin/rpm', 'bin/rpm']) {
    const path = join(root, location)
    if (await access(path, constants.X_OK).then(() => true, () => false)) return path
  }
}

async function rpmPackages(root) {
  const database = await rpmDatabase(root)
  if (!database) return []
  const program = await rpmProgram(root)
  if (!program) return []
  // 固定查询检测到的本机库；失败或输出超限时不采纳任何部分回执。
  const args = ['--query', '--all', '--queryformat', '%{NAME}\\n', '--dbpath', database, '--noplugins']
  const { stdout } = await execute(program, args, rpmOptions).catch(() => ({ stdout: '' }))
  // 公钥也有 RPM 数据库记录，但它不是安装的应用或运行库。
  return stdout.split(/\r?\n/).filter(name => /^[a-z0-9_.+-]+$/i.test(name) && name !== 'gpg-pubkey')
}

// root 只供本模块的定向测试替换；包管理器记录不是文件可用性的证明。
export async function installedPackages(root = '/') {
  const sources = await Promise.all([debPackages(root), archPackages(root), rpmPackages(root)])
  return new Set(sources.flat())
}
