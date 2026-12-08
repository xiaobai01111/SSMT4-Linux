"""只在临时 HOME 构造有交付单的游戏包；正文始终通过实际回环下载服务获取。"""

from base64 import b64decode
from contextlib import contextmanager
from dataclasses import dataclass, field
from hashlib import md5, sha256
from pathlib import Path
import io
import json
import subprocess
import sys
import zipfile

from download.seed import environment, seed_resource_index

GAME = 'fixture-game'
FOLDER = '星海 Windows'
ENTRY = '客户端/Win 64/example.exe'
# 有效 PNG 也供真实 Electron 渲染，不用绕过图像加载的替身。
ART = b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aVEkAAAAASUVORK5CYII=')
# 多个 .exe 属于同一文件树；内容故意不是安装器，误执行会使测试失败。
TREE = {ENTRY: b'game executable data', '媒体/setup.exe': b'not an installation directive',
        '媒体/CursorHi@1.25x.png': b'cursor pixels', '空 文件.txt': b''}


def encoded(value):
    return json.dumps(value, ensure_ascii=False, separators=(',', ':')).encode()


def descriptor(path, body):
    return dict(path=path, size=len(body), sha256=sha256(body).hexdigest())


def request_name(asset):
    # HTTP 日志和 Sophon 块只引用路径名；主机和端口只属于本轮服务地址。
    url, = asset['urls']
    return url.rsplit('/', 1)[1]


def release_path(channel, quality):
    return f'manifests/releases/{channel}/{quality or "default.quality"}.json'


def package(directory, releases, companions=None):
    config = f"""type='game'
version=1
id='{GAME}'
game='星海测试'
default_channel='cn'
default_quality='tree'
[channels.cn]
name='测试服'
[quality_names]
tree='完整文件'
[entrypoints]
icon='art.png'
background='art.png'
catalog='manifests/index.json'
"""
    data = {'art.png': ART, 'sources.toml': config.encode()}
    data.update(companions or {})
    write_package(directory, data, ReleaseCatalog(GAME, releases))


def fixture_path(directory, name):
    # 正式清单提供文件名，但不能决定临时目录之外的读写位置。
    relative = Path(name)
    assert not relative.is_absolute() and '..' not in relative.parts, name
    return directory / relative


@dataclass(frozen=True)
class ReleaseCatalog:
    game: str
    targets: list


def write_package(directory, data, catalog):
    references = []
    for target in catalog.targets:
        selection = target['selection']
        path = release_path(selection['channel'], selection['quality'])
        # 保留末尾换行，冻结摘要必须证明原始字节，而非重新序列化的 JSON。
        data[path] = encoded(target) + b'\n'
        references.append(dict(selection=selection, path=path, sha256=sha256(data[path]).hexdigest()))
    index = dict(schema=2, type='game-install', gameId=catalog.game, releases=references)
    data['manifests/index.json'] = encoded(index)
    # 图像、来源、索引与目标都由同一交付单按字节核对。
    files = [descriptor(path, body) for path, body in data.items()]
    data['manifests/package.json'] = encoded(dict(schema=1, type='game', id=catalog.game, files=files))
    for name, raw in data.items():
        dest = fixture_path(directory, name)
        dest.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        dest.write_bytes(raw)


def zipped(tree):
    buffer = io.BytesIO()
    # 包装根故意不同于游戏文件夹；只去掉清单明确声明的一层。
    with zipfile.ZipFile(buffer, 'w', zipfile.ZIP_DEFLATED) as archive:
        for path, body in tree.items():
            archive.writestr('包装/' + path, body)
    return buffer.getvalue()


@dataclass
class Media:
    http: Path
    port: str
    rules: dict = field(default_factory=dict)
    companions: dict = field(default_factory=dict)

    def asset(self, item, gate=None):
        path, body = item
        # HTTP 路径和本机文件名分离，下载布局必须由清单的 path 决定。
        key = f'asset{len(self.rules)}'
        filename = f'{key}.bin'
        (self.http / filename).write_bytes(body)
        url = f'http://127.0.0.1:{self.port}/{key}'
        response = dict(archive=filename, repeat=True)
        # 只阻塞正文，HEAD 和探测照常返回，控制命令不需要猜测定时。
        if gate:
            response.update(gate_body=[0, gate], paced_gate=True)
        self.rules['/' + key] = [response]
        # 同一份未知游戏的发布目标覆盖两种整文件凭据。
        digest = {'md5': md5(body).hexdigest()} if path == '媒体/setup.exe' else {'sha256': sha256(body).hexdigest()}
        return dict(path=path, size=len(body), urls=[url], hash=digest)

    def archive(self, tree, setup=None):
        body = zipped(tree)
        # 这是单 ZIP 的有序字节段，不是两份候选镜像，也不是原生多磁盘 ZIP。
        parts = ['媒体/game.zip.001', '媒体/game.zip.002']
        half = len(body) // 2
        assets = [self.asset(pair) for pair in zip(parts, [body[:half], body[half:]])]
        action = dict(kind='archive', format='zip', parts=parts, root='包装', unpackedBytes=sum(map(len, tree.values())))
        if setup:
            action.update(setup=setup['setup'], entrySha256=setup['entrySha256'])
        return assets, action


def release(quality, assets, install):
    selection = dict(channel='cn', quality=quality, version='1.0')
    return dict(schema=1, type='game-install-target', gameId=GAME, selection=selection,
                entry=ENTRY, assets=assets, install=install)


@contextmanager
def prepared_packages(fx):
    fx.home.mkdir(exist_ok=True)
    (fx.home / '.tmp').mkdir(mode=0o700, exist_ok=True)
    if fx.root.exists():
        raise ValueError('验收需要全新的 HOME，不得覆盖真实游戏资源')
    # 在写入夹具包之前通过正式首启登记空布局，而不是让启动接管已有业务文件。
    subprocess.run([fx.binary, 'db', 'migrate'], cwd=fx.home, env=environment(fx.home),
                   check=True, stdout=subprocess.PIPE, timeout=15)
    seed_resource_index(fx.home)
    media = Media(fx.http, (fx.http / 'ports').read_text().splitlines()[0])
    yield media
    (fx.http / 'scenario.json').write_bytes(encoded(media.rules))
    # 通过启动入口扫描资源，而不向 game_resources 手工塞入 SQL 记录。
    subprocess.run([fx.binary, 'storage-bootstrap'], cwd=fx.home, env=environment(fx.home),
                   check=True, stdout=subprocess.PIPE, timeout=15)


def seed(fx, gate=False, wizard=None):
    with prepared_packages(fx) as media:
        tree = dict(TREE)
        # 实际阻塞一个大成员，其他小文件可先发布，用来验证重启不会重下它们。
        if gate:
            tree['媒体/volume.dat'] = b'0123456789abcdef' * 131072
        assets = [media.asset(item, 'body' if item[0].endswith('volume.dat') else None) for item in tree.items()]
        releases = [release('tree', assets, dict(kind='files')), release('split', *media.archive(TREE))]
        if wizard:
            releases.extend(wizard(media))
        package(fx.root / 'resource/Game' / FOLDER, releases, media.companions)
    return tree


if __name__ == '__main__':
    from support.host import Fixture
    binary, home, http = (Path(arg).resolve() for arg in sys.argv[1:4])
    seed(Fixture(binary, home, http), gate=True)
