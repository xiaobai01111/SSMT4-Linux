"""由请求和脚本独立计算响应，用于测试客户端的定界与身份检查。"""

import re


def fixture_body(size, variant, block_size):
    # A 的每个偏移都可以独立生成。等长 B 只改变第二块的第一个字节。
    data = bytearray((offset * 31 + 7) % 251 for offset in range(size))
    if variant == "B" and block_size < size:
        data[block_size] ^= 255
    return bytes(data)


def entity_tag(options):
    # 用 JSON null 去掉头，用完整字符串发送弱标签或人为复用某个强标签。
    return options.get("etag", f'"fixture-{options.get("variant", "A")}"')


def content_bounds(value, length):
    match = re.fullmatch(r"bytes=(\d+)-(\d+)", value)
    # 夹具只接收下载器使用的单个有明确首尾的范围。
    if match is None:
        return None
    first, last = map(int, match.groups())
    if first >= length or last < first:
        return None
    # HTTP 终点包含末字节，切片使用半开区间。
    return first, min(last + 1, length)


def can_slice(options, request):
    given = request.get("If-Range")
    current = entity_tag(options)
    # 弱标记或不匹配的 If-Range 会触发正常的整文件响应。
    same = given is None or (given == current and given.startswith('"'))
    return options.get("range", True) and same and request.get("Range") is not None


def archive_bytes(directory, filename):
    # 规则只可命名夹具根内的普通单文件，既不跟随链接也不接受带目录的名字。
    if not isinstance(filename, str) or not re.fullmatch(r"[\w-]+\.(?:tar(?:\.(?:gz|xz|zst))?|zip|bin)", filename):
        raise ValueError(f"测试正文名无效：{filename!r}")
    path = directory / filename
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"测试归档不是普通文件：{filename}")
    return path.read_bytes()


def select_bytes(options, request, directory):
    # 显式错误状态不需要构造正文。
    if "status" in options:
        return options["status"], b"", None
    size = options.get("size", 65537)
    variant = options.get("variant", "A")
    block_size = options.get("block_size", 4096)
    # 完整归档与合成实体共享同一处 Range 和 If-Range 裁决。
    filename = options.get("archive")
    data = archive_bytes(directory, filename) if filename else fixture_body(size, variant, block_size)
    if not can_slice(options, request):
        return 200, data, None
    bounds = content_bounds(request["Range"], len(data))
    if bounds is None:
        return 416, b"", f"bytes */{len(data)}"
    first, end = bounds
    return 206, data[first:end], f"bytes {first}-{end - 1}/{len(data)}"


def assemble_headers(options, content_range, size):
    tag = entity_tag(options)
    # 头用键值对列表保存，以便发出客户端必须拒绝的重复或矛盾的长度头。
    headers = [("ETag", tag), ("Content-Range", content_range)]
    framing = options.get("framing", "length")
    if framing == "length":
        headers.append(("Content-Length", size))
    if framing in ("chunked", "broken-chunked"):
        headers.append(("Transfer-Encoding", "chunked"))
    if framing in ("close", "broken-chunked") or "short" in options:
        headers.append(("Connection", "close"))
    overridden = options.get("headers", [])
    names = {name.lower() for name, _ in overridden}
    kept = [(name, value) for name, value in headers if name.lower() not in names]
    return [(name, value) for name, value in kept + overridden if value is not None]


def encode_chunk(data, framing):
    if framing in ("chunked", "broken-chunked") and data:
        return f"{len(data):x}\r\n".encode() + data + b"\r\n"
    return data
