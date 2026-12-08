"""两份真实 Sophon 索引：新文件共用压缩块，已有主程序的块不应下载。"""

from hashlib import md5
from game.seed import ENTRY, release, request_name


def varint(value):
    # protobuf varint 以低七位先行；本例只需要非负的长度与偏移。
    out = bytearray()
    while value >= 128:
        out.append((value & 127) | 128)
        value >>= 7
    out.append(value)
    return bytes(out)


def field(tag, value):
    if isinstance(value, int):
        return varint(tag << 3) + varint(value)
    # 字符串和嵌套消息使用同一种长度前缀，不依赖额外语言绑定。
    return varint((tag << 3) | 2) + varint(len(value)) + value


def frame(body):
    # 单段单个 raw block 是合法的 Zstandard 帧，不依赖 CI 机器额外安装压缩器。
    assert len(body) < 65536
    header = b'\x20' + bytes([len(body)]) if len(body) < 256 else b'\x60' + (len(body) - 256).to_bytes(2, 'little')
    return b'\x28\xb5\x2f\xfd' + header + (len(body) * 8 + 1).to_bytes(3, 'little') + body


def block(media, name, body):
    # 块摘要覆盖实际下载的同一份压缩帧，避免生成两份看似相同的载荷。
    packed = frame(body)
    asset = media.asset((name, packed))
    key = request_name(asset).encode()
    digest = md5(packed).hexdigest().encode()
    chunk = field(1, key) + field(4, len(packed)) + field(5, len(body)) + field(7, digest)
    return asset, chunk


def output(name, body, chunk):
    # 文件摘要覆盖解码后的正文，同一块可以由多条输出记录引用。
    record = field(1, name.encode()) + field(2, chunk) + field(4, len(body)) + field(5, md5(body).hexdigest().encode())
    return field(1, record)


def component(media, raw):
    # 文件名和解压凭据使用同一个官方协议摘要。
    digest = md5(raw).hexdigest()
    path = f'manifests/sophon/{digest}.zst'
    media.companions[path] = frame(raw)
    return dict(manifest=path, unpackedMd5=digest, unpackedBytes=len(raw), chunkPrefix=f'http://127.0.0.1:{media.port}/')


def release_with_blocks(media):
    keep, shared = b'current entry', b'one download, two outputs'
    first = block(media, 'keep', keep)[1]
    second = block(media, 'shared', shared)[1]
    records = [output(ENTRY, keep, first) + output('Data/a.bin', shared, second), output('Voice/b.bin', shared, second)]
    return [release('blocks', [], dict(kind='sophon', components=[component(media, raw) for raw in records]))]
