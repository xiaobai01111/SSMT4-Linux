"""准备桌面和安装测试的私有来源；目录必须是一次性 HOME，HTTP 仅绑定回环。"""

from contextlib import closing
from dataclasses import dataclass
from hashlib import sha256, sha512
from pathlib import Path
import json
import os
import shutil
import sqlite3
import subprocess
import sys
from download.archives import BLOCK, generate, packages
from download.assets import SOURCES, assets, default_asset, families

SECOND = f"bytes={BLOCK}-{2 * BLOCK - 1}"
FIRST = f"bytes=0-{BLOCK - 1}"


def environment(home):
    env = dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(home / '.local/share'),
               XDG_CONFIG_HOME=str(home / '.config'), XDG_CACHE_HOME=str(home / '.cache'))
    # 仅在该 HOME 已准备好包装器时使用它；系统的其它命令仍来自原 PATH。
    env['PATH'] = str(home / 'bin') + os.pathsep + os.environ['PATH']
    # 强杀不会运行宿主的析构；残余会话 socket 随临时 HOME 一起清理。
    env['TMPDIR'] = str(home / '.tmp')
    for name in ('SSMT4_DOWNLOAD_SOCKET', 'SSMT4_DESKTOP_PORT', 'SSMT4_WORKTREE_RESOURCES'):
        env.pop(name, None)
    return env


@dataclass
class Archive:
    filename: str
    size: int
    digest: str


def make_archives(directory):
    result = {}
    for key, package in packages().items():
        path = generate(directory, package)
        # ZIP 走 SHA-512，其余走 SHA-256；业务 URL 不携带真实文件扩展名。
        body = path.read_bytes()
        digest = sha512(body) if path.suffix == '.zip' else sha256(body)
        result[key] = Archive(path.name, len(body), digest.hexdigest())
    return result


def cache_database(root):
    return closing(sqlite3.connect(root / 'config' / 'ssmt4.sqlite3'))


def read_snapshot(root, kind):
    with cache_database(root) as db:
        value, = db.execute('SELECT value FROM cache WHERE key=?', (f'catalog:{kind}',)).fetchone()
    return json.loads(value)


def write_snapshot(root, kind, snapshot):
    # 测试只替换完整负载，不续期数据库里由助手生成的到期时间。
    with cache_database(root) as db, db:
        changed = db.execute('UPDATE cache SET value=? WHERE key=?',
                             (json.dumps(snapshot, ensure_ascii=False), f'catalog:{kind}'))
        assert changed.rowcount == 1


def seed_link(fx, asset):
    snapshot = read_snapshot(fx.root, asset.kind)
    record = snapshot['catalog']
    version, = (v for f in record['payload'] for v in f['versions'] if v['id'] == asset.id)
    # 清单保留唯一归属证据但不再提供链接；绕过独立链接的实现无法凑巧装好。
    download = version.pop('download')
    link = {**version, **download}
    assert 'familyId' not in link
    snapshot['links'][asset.id] = dict(fetched_at=record['fetched_at'], lifetime=record['lifetime'], payload=link)
    write_snapshot(fx.root, asset.kind, snapshot)


def version(asset, port, archive):
    return dict(id=asset.id, version=asset.tag, arch=asset.arch, source=SOURCES[asset.family],
                size=archive.size, download=dict(url=f'http://127.0.0.1:{port}/{asset.id}',
                                                 checksum=archive.digest))


def seed_resource_index(home):
    # 活动清单由各场景准备；此分发索引只给生产引导提供离线基线。
    index = home / 'resource/resource/sources.toml'
    index.parent.mkdir(parents=True, exist_ok=True)
    if not index.exists():
        index.write_text('version = 1\nsources = []\n')


def write_source(home, kind):
    resources = home / '.SSMT4-Linux/resource' / kind.capitalize()
    resources.mkdir(parents=True)
    # 首次启动会扫描整个资源根；须在第一个助手运行前写完三种来源。
    # 只给旧 WineHQ 家族显式标记 source，其余省略字段以覆盖旧版 binary 默认值。
    # 空附件列表避免联网；真正的下载仍由有效期内的缓存指向回环 HTTP 夹具。
    sections = ['version=1', '[api]', "github_releases='https://component.invalid/repos'"]
    for family in families(kind):
        policy = "package_type='source'\n" if family == 'fixture-winehq' else ''
        sections.append(f"[[sources]]\nid='{family}'\nname='{SOURCES[family]}'\nprovider='github_releases'\nrepo='fixture/{family}'\n{policy}[sources.assets]")
    (resources / 'sources.toml').write_text('\n'.join(sections) + '\n')


def seed_kind(binary, home, catalog):
    kind, items = catalog
    root = home / '.SSMT4-Linux'
    # 让真实助手先读取活动清单并发布带指纹的空目录；空附件列表不请求上游。
    subprocess.run([binary, 'ui-' + kind, 'remote'], cwd=home, env=environment(home),
                   stdout=subprocess.PIPE, check=True, timeout=15)
    snapshot = read_snapshot(root, kind)
    manifest = root / 'resource' / kind.capitalize() / 'sources.toml'
    fingerprint = sha256(b'proton-native-v1\0' + os.fsencode(os.uname().machine) + b'\0' + manifest.read_bytes())
    assert snapshot['fingerprint'] == fingerprint.hexdigest(), manifest
    # 每个家族与整份清单的成功时间必须一致，否则该来源可能回退到公网解析。
    fetched_at = snapshot['catalog']['fetched_at']
    for family in items:
        family['fetchedAt'] = fetched_at
    snapshot['catalog'] = dict(fetched_at=fetched_at, lifetime=86400, payload=items)
    write_snapshot(root, kind, snapshot)


def responses(archive, release):
    base = dict(archive=archive.filename, repeat=True)
    name = release.split('.')[1]
    if name in ('first', 'queued', 'cancel', 'paused'):
        return [dict(base, match={'Range': SECOND}, gate_body=[0, release], paced_gate=True), base]
    # 坏归档与坏摘要分别覆盖下载成功后的解包错误和完整性错误。
    return [dict(repeat=True)] if name == 'bad' else [base]


def catalog(kind, transport, rules):
    port, archives = transport
    items = {key: dict(id=key, name=SOURCES[key], versions=[], error=None) for key in families(kind)}
    releases = list(assets(kind))
    if kind == 'proton':
        # 分页测试的每一个候选都是真实可下载的附件；未发请求才能证明取消发生在排队期。
        releases.extend(default_asset(f'proton.wait-{i}') for i in range(51))
    for asset in releases:
        archive = archives[asset.package]
        rules['/' + asset.id] = responses(archive, asset.id)
        # 损坏实体及摘要错误是不同的失败窗口，目录中仍须使用该用例自己的长度与摘要。
        checked = expected(archive, asset.id.split('.')[1])
        items[asset.family]['versions'].append(version(asset, port, checked))
    return kind, list(items.values())


def expected(archive, name):
    if name == 'bad':
        # 与 HTTP 夹具默认等长合成实体 A 的真实 SHA-256 一致。
        return Archive('', 65537, '186ecbca9e96dd4161bddd2a1b83578f69841c33036c83244c72e9d7ee1fd058')
    if name == 'wrong-digest':
        return Archive(archive.filename, archive.size, '0' * len(archive.digest))
    return archive


def seed(binary, home, http):
    # 不允许对已有用户库运行；测试仅在新目录中写入一次。
    if (home / '.SSMT4-Linux').exists():
        raise ValueError('HOME 已有应用数据，请使用新的临时目录')
    home.mkdir(parents=True, exist_ok=True)
    (home / '.tmp').mkdir(exist_ok=False)
    # 让正式首启登记空布局，不把稍后写入的组件清单当成首次授权依据。
    subprocess.run([binary, 'db', 'migrate'], cwd=home, env=environment(home),
                   check=True, stdout=subprocess.PIPE, timeout=15)
    seed_resource_index(home)
    install_wrapper(home)
    rules = {}
    kinds = ('proton', 'dxvk', 'vkd3d')
    # 同一归档可服务多个标签和重装，始终由 Range 服务读取真实文件内容。
    transport = (http / 'ports').read_text().splitlines()[0], make_archives(http)
    for kind in kinds:
        write_source(home, kind)
    for kind in kinds:
        seed_kind(binary, home, catalog(kind, transport, rules))
    # 原子发布规则；正在运行的服务不会看到半份 JSON。
    pending = http / 'scenario.tmp'
    pending.write_text(json.dumps(rules))
    pending.replace(http / 'scenario.json')


def install_wrapper(home):
    # 将系统解包器路径固定在私有目录，以免包装器通过 PATH 递归启动自己。
    actual = shutil.which('bsdtar')
    if not actual:
        raise FileNotFoundError('请先安装 bsdtar')
    tools = home / 'bin'
    tools.mkdir(exist_ok=False)
    (tools / 'real-bsdtar').symlink_to(Path(actual).resolve())
    wrapper = tools / 'bsdtar'
    shutil.copyfile(Path(__file__).with_name('tar.py'), wrapper)
    wrapper.chmod(0o755)


if __name__ == '__main__':
    binary, home, http = map(Path, sys.argv[1:])
    seed(binary.resolve(), home.resolve(), http.resolve())
