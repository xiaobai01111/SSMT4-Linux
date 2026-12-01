"""两份真实 Sophon 索引：新文件共用压缩块，已有主程序的块不应下载。"""

from hashlib import md5
from game.seed import ENTRY, release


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


def output(name, body, asset):
    packed = frame(body)
    # 复用官方 protobuf 字段；文件摘要覆盖原文，块摘要覆盖下载到的压缩帧。
    chunk = field(1, asset) + field(4, len(packed)) + field(5, len(body)) + field(7, md5(packed).hexdigest().encode())
    record = field(1, name.encode()) + field(2, chunk) + field(4, len(body)) + field(5, md5(body).hexdigest().encode())
    return field(1, record)


def release_with_blocks(media):
    prefix = f'http://127.0.0.1:{media.port}/'
    keep, shared = b'current entry', b'one download, two outputs'
    def asset(name, body):
        url, = media.asset((name, frame(body)))['urls']
        return url.removeprefix(prefix).encode()
    first, second = asset('keep', keep), asset('shared', shared)
    records = [output(ENTRY, keep, first) + output('Data/a.bin', shared, second), output('Voice/b.bin', shared, second)]
    components = []
    for raw in records:
        path = f'manifests/sophon/{md5(raw).hexdigest()}.zst'
        media.companions[path] = frame(raw)
        components.append(dict(manifest=path, unpackedMd5=md5(raw).hexdigest(), unpackedBytes=len(raw), chunkPrefix=prefix))
    return [release('blocks', [], dict(kind='sophon', components=components))]
