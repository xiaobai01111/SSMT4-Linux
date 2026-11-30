"""生成真正的压缩归档；路径、链接与执行位直接取自每种发行布局的独立样例。"""

from dataclasses import dataclass
from functools import cache
from pathlib import Path
import io
import random
import struct
import subprocess
import tarfile
import tempfile
import zipfile

BLOCK = 1024 * 1024
# 脚本只留下可探测的副作用，夹具本身不调用它，安装或枚举也不应执行上游文件。
SCRIPT = b'#!/bin/sh\ntouch "$HOME/upstream-ran"\n'


def pe(machine=0x8664, flags=0x2022):
    # 生成 DOS、PE/COFF 和可选头，不含可执行代码；测试读取文件而不加载动态库。
    image = bytearray(512)
    image[:2] = b'MZ'
    struct.pack_into('<I', image, 0x3c, 0x80)
    image[0x80:0x84] = b'PE\0\0'
    magic, size = (0x20b, 240) if machine == 0x8664 else (0x10b, 224)
    struct.pack_into('<HHIIIHH', image, 0x84, machine, 0, 0, 0, 0, size, flags)
    struct.pack_into('<H', image, 0x98, magic)
    return bytes(image)


@cache
def padding():
    # 三类的暂停用例都需要跨两个确认块；伪随机字节在 gzip/zstd 后仍足够大。
    return random.Random(203).randbytes(2 * BLOCK + 17)


@dataclass(frozen=True)
class Package:
    filename: str
    wrapper: str
    files: dict


@cache
def packages():
    # 以选定负载根为基准列举文件，生成归档时才加包装层；str 值是相对软链接。
    dll64, dll32 = pe(), pe(0x14c)
    return {
        # 恢复屏障在三条真实 x 记录后杀宿主；不要把包装目录本身单列成第四项。
        'proton': Package('proton.tar.gz', 'Fixture/', {'proton': SCRIPT, 'launcher': 'proton', 'padding': padding()}),
        'dxvk': Package('dxvk.zip', '', {'x64/dxgi.dll': dll64, 'LICENSE': b'DXVK', 'padding': padding()}),
        'vkd3d': Package('vkd3d.tar.zst', 'vkd3d-proton-v2.14/', {
            'x86/d3d12.dll': dll32, 'x64/d3d12core.dll': dll64, 'setup.sh': SCRIPT, 'padding': padding()}),
        # 平铺的相对入口须仍指向同树内具有执行位的脚本。
        'flat': Package('flat.tar.xz', '', {'proton': 'tools/proton', 'tools/proton': SCRIPT, 'version': b'flat'}),
        'standard': Package('standard.tar.gz', 'dxvk-2.5/', {'x32/dxgi.dll': dll32, 'x64/d3d11.dll': dll64,
                                                            'setup.sh': SCRIPT, 'LICENSE': b'keep this license'}),
        'sarek': Package('sarek.tar.gz', 'dxvk-sarek-1.14.1/', {'build/x64/dxgi.dll': dll64,
                                                             'build/x32/d3d9.dll': dll32, 'dxvk.conf': b'sarek'}),
        # 单 x32 和带隐藏桥接运行时的 ZIP 都应完整保留，不能仅提取匹配的 DLL。
        'd7vk': Package('d7vk.zip', '', {'x32/ddraw.dll': dll32}),
        'remix': Package('remix.zip', '', {'d3d9.dll': dll32, '.trex/bridge.exe': b'bridge',
                                          '.trex/tools/config.json': b'{}', 'rtx.conf': b'remix'}),
        'winehq': Package('winehq.tar.xz', 'vkd3d-1.14/', {'include/vkd3d.h': b'/* header */', 'setup.sh': SCRIPT}),
        # 同样含 DLL 文件名的反例：文本、无 DLL 标志、越界偏移及非普通文件。
        'text': Package('text.tar.gz', '', {'x64/dxgi.dll': b'not a DLL'}),
        'not-dll': Package('image.zip', '', {'x64/dxgi.dll': pe(flags=0x22)}),
        'offset': Package('offset.zip', '', {'d3d9.dll': b'MZ' + bytes(58) + b'\xff' * 4}),
        'link': Package('link.tar.gz', '', {'x64/dxgi.dll': '../data', 'data': dll64}),
        'two-roots': Package('roots.tar.gz', '', {'first/x64/dxgi.dll': dll64, 'second/x86/d3d9.dll': dll32}),
    }


def mode(name):
    return 0o755 if Path(name).name in ('proton', 'setup.sh') else 0o644


def add_member(output, name, data):
    member = tarfile.TarInfo(name)
    member.mode = mode(name)
    if isinstance(data, str):
        # 写入软链接本身而非解引用内容，以便验证安装前后的链接目标。
        member.type, member.linkname = tarfile.SYMTYPE, data
        output.addfile(member)
    else:
        member.size = len(data)
        output.addfile(member, io.BytesIO(data))


def make_tar(path, package, compression):
    with tarfile.open(path, mode='w:' + compression) as output:
        for name, data in package.files.items():
            add_member(output, package.wrapper + name, data)


def make_zip(path, package):
    # ZIP 样例只存真实文件；不借用 tar 的链接或权限约定。
    with zipfile.ZipFile(path, 'w') as output:
        for name, data in package.files.items():
            output.writestr(package.wrapper + name, data)


def make_zstd(path, package):
    # libarchive 加 zstd，不依赖当前 Python 带有 zstandard 或宿主安装外部 zstd CLI。
    with tempfile.NamedTemporaryFile(dir=path.parent, suffix='.tar') as source:
        make_tar(source.name, package, '')
        subprocess.run(['bsdtar', '-c', '--zstd', '-f', path, '@' + source.name], check=True)


def generate(directory, package):
    path = directory / package.filename
    if path.suffix == '.zip':
        make_zip(path, package)
    elif path.suffix == '.zst':
        make_zstd(path, package)
    else:
        make_tar(path, package, path.suffix[1:])
    return path
