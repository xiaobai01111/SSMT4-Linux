"""从固定的 Runtime 根读取模块索引，仅将校验过的原始字节放进交付快照。"""
from contextlib import ExitStack
import math
import os
from pathlib import Path
import re
import stat
import sys
import tomllib

# 声明内容可随资源更新，业务入口要求的逻辑名必须齐全。
REQUIRED = {"gameProfileDefaults", "gameRuntimeDefaults", "gameRuntimeForm", "environment", "loaders",
            "artifactPolicy", "loaderPolicy", "loaderDefaults", "modWorkspaces", "modPreferences", "toolSettings",
            "componentLibraries", "gameEnvironments", "hostGraphicsDiagnostics", "nativeLogRules", "websiteCatalog"}
LIMIT = 1 << 20
# 分隔符和后缀单独匹配，不能让路径库先把点段或空段规整掉。
MODULE = re.compile(r"[a-zA-Z0-9_-]{1,96}")
PATH = re.compile(r"(?:[a-zA-Z0-9_-]{1,96}/){1,8}[a-zA-Z0-9_-]{1,96}\.toml")
DIRECTORY = os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY


def portable(value):
    # TOML 日期、非有限浮点和保留键都不能进入跨进程的普通对象。
    if isinstance(value, dict):
        return not {"constructor", "prototype", "__proto__"}.intersection(value) and all(map(portable, value.values()))
    if isinstance(value, list):
        return all(map(portable, value))
    if isinstance(value, int):
        return -(2**63) <= value < 2**63
    return isinstance(value, str) or isinstance(value, float) and math.isfinite(value)


def parent_handle(stack, root, folders):
    # 依次打开每个目录分量。根目录已固定，随后不再解析完整路径。
    parent = root
    for folder in folders:
        parent = os.open(folder, DIRECTORY, dir_fd=parent)
        stack.callback(os.close, parent)
        if ".git" in os.listdir(parent):
            raise ValueError(f"模块目录包含独立仓库 {folder}")
    return parent


def pinned_file(parent, leaf, stack):
    # O_PATH 只固定条目身份，检查文件类型之前不会访问设备或阻塞于管道。
    file = os.open(leaf, os.O_PATH | os.O_NOFOLLOW, dir_fd=parent)
    stack.callback(os.close, file)
    info = os.fstat(file)
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size > LIMIT:
        raise ValueError(f"运行声明文件无效 {leaf}")
    return file


def module_bytes(root, relative):
    # 父目录和文件句柄随本次读取一并释放。
    with ExitStack() as stack:
        *folders, leaf = relative.split("/")
        parent = parent_handle(stack, root, folders)
        file = pinned_file(parent, leaf, stack)
        # 从固定的描述符读取，并在文件继续增长时按上限截断、拒绝。
        with Path(f"/proc/self/fd/{file}").open(mode="rb") as stream:
            raw = stream.read(LIMIT + 1)
    if len(raw) > LIMIT:
        raise ValueError(f"运行声明过大 {relative}")
    return raw


def declaration(root, relative):
    # 语法错误需保留具体模块名，便于定位资源快照中的错误文件。
    try:
        raw = module_bytes(root, relative)
        data = tomllib.loads(raw.decode("utf-8"))
    except (OSError, ValueError) as error:
        raise ValueError(f"读取运行声明失败 {relative} {error}") from error
    if not data or not portable(data):
        raise ValueError(f"运行声明内容无效 {relative}")
    return data, raw


def check_version(index, raw):
    # 旧随包快照没有版号。新快照必须能由更新器在前三行内探测到同一版本。
    if "version" not in index:
        return
    value = index["version"]
    part = r"(?:0|[1-9][0-9]{0,19})"
    if not isinstance(value, str) or not re.fullmatch(rf"{part}\.{part}\.{part}", value) or max(map(int, value.split("."))) >= 2**64:
        raise ValueError("运行索引 version 必须为规范的 major.minor.patch")
    header = b"".join(raw.splitlines(keepends=True)[:3])
    if len(header) > 4096 or tomllib.loads(header.decode()).get("version") != value:
        raise ValueError("运行索引前三行缺少有效的 version")


def module_table(index):
    # 索引只有一张表。文件别名以不区分大小写的介质为准。
    modules = index.get("modules")
    if "abi" in index and (type(index["abi"]) is not int or index["abi"] != 1):
        raise ValueError("运行索引的 ABI 与主程序不兼容")
    if set(index) - {"version", "modules", "distribution", "abi"} or not isinstance(modules, dict):
        raise ValueError("索引必须登记 [modules] 表")
    if missing := REQUIRED.difference(modules):
        raise ValueError(f"缺少运行模块 {sorted(missing)}")
    return modules


def valid_entry(name, path):
    return MODULE.fullmatch(name) and isinstance(path, str) and PATH.fullmatch(path)


def index_entries(index):
    # 索引中即使是未来版本增加的模块，也必须符合相同的路径约束。
    names, paths = set(), set()
    for name, path in module_table(index).items():
        if not valid_entry(name, path) or name.lower() in names or path.lower() in paths:
            raise ValueError(f"运行模块名称或路径无效、重复 {name}")
        names.add(name.lower())
        paths.add(path.lower())
        yield name, path


def distribution_entry(root, path, modules):
    # 该文件只随安装包发布，禁止同时登记为可同步的普通模块。
    if not isinstance(path, str) or not PATH.fullmatch(path):
        raise ValueError("随包信任声明的路径无效")
    if path.lower() in {relative.lower() for _, relative in modules}:
        raise ValueError("随包信任声明不能同时是可更新的运行模块")
    _, raw = declaration(root, path)
    return path, raw


def declarations(root):
    # 快照保留原始索引和对应文件，不能根据扫描结果重新生成索引。
    index, raw = declaration(root, "sources.toml")
    check_version(index, raw)
    yield "sources.toml", raw
    modules = list(index_entries(index))
    if (distribution := index.get("distribution")) is not None:
        yield distribution_entry(root, distribution, modules)
    for name, path in modules:
        data, raw = declaration(root, path)
        if name == "toolSettings" and not isinstance(data.get("tools"), list):
            raise ValueError(f"工具声明缺少表单 {path}")
        yield path, raw


def main(source, destination=None):
    # 检查模式和复制模式从同一个固定目录句柄读取。
    with ExitStack() as stack:
        root = os.open(source, DIRECTORY)
        stack.callback(os.close, root)
        if ".git" in os.listdir(root):
            raise ValueError("Runtime 目录不能是独立仓库")
        # 目标目录只在所有文件通过检查后创建。校验和复制使用同一次读取的字节。
        files = list(declarations(root))
    if destination:
        publish(Path(destination), files)


def publish(target, files):
    try:
        # 必须创建新目录，防止已有文件、链接或未登记的模块混入。
        target.mkdir(mode=0o755)
        for relative, raw in files:
            path = target / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(raw)
    except OSError as error:
        raise ValueError(f"无法写入运行快照 {target} {error}") from error


if __name__ == "__main__":
    try:
        main(*sys.argv[1:])
    except (OSError, ValueError, RecursionError) as error:
        sys.exit(f"无法按 resource/Runtime/sources.toml 打包，请恢复资源：{error}")
