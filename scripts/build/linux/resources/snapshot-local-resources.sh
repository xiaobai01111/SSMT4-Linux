#!/usr/bin/env bash
set -euo pipefail
# 后续会切换到 resource/，因此暂存路径必须是绝对路径。
destination=${1:?请提供绝对暂存目录}
# 独立 Git 索引只负责选路径；解包目录不能误用外层主仓库的索引。
# 已跟踪的父目录可能被链接替换，检查时必须从外到内。
# 清单只检查是否交付，版本和发布说明仍由 Rust 校验。
# 先收集完路径再写出，避免把资源树内的暂存目录也收入快照。
# 复制为独立文件，之后编辑源文件不会改变本次构建内容。
python3 - "$destination" <<'PY'
import os
from pathlib import Path
import shutil
import subprocess
import sys


def candidates():
    if os.path.lexists('.git'):
        command = ['git', 'ls-files', '-z', '--cached', '--others', '--exclude-standard',
                   '--deduplicate', '--', 'Game', ':(glob)*/sources.toml']
    else:
        command = ['find', 'Game', '-name', '.git', '-prune', '-o', '-type', 'f', '-print0']
        yield from (entry / 'sources.toml' for entry in Path('.').iterdir())
    yield from (Path(os.fsdecode(path)) for path in subprocess.check_output(command).split(b'\0') if path)


def regular_file(path):
    if {'.git', '.gitignore', '.gitattributes', '.gitmodules'}.intersection(path.parts):
        return False
    for parent in reversed(path.parents[:-1]):
        if parent.is_symlink() or os.path.lexists(parent / '.git'):
            return False
    return not path.is_symlink() and path.is_file()


destination = Path(sys.argv[1])
if not destination.is_absolute():
    sys.exit(f'暂存目录必须是绝对路径：{destination}')
source = Path('resource')
if source.is_symlink() or not source.is_dir():
    sys.exit('缺少资源目录：resource/')
os.chdir(source)
game = Path('Game')
if game.is_symlink() or not game.is_dir() or os.path.lexists(game / '.git'):
    sys.exit('缺少游戏资源目录：resource/Game')

files = {path for path in candidates() if path.parts[0] != 'Runtime' and regular_file(path)}
for manifest in (Path('resource/sources.toml'), Path('SSMT4-Linux/sources.toml')):
    if manifest not in files:
        sys.exit(f'缺少资源清单：resource/{manifest}')
destination.mkdir(parents=True, exist_ok=True)
if any(destination.iterdir()):
    sys.exit(f'暂存目录必须为空：{destination}')
(destination / game).mkdir()
for path in files:
    target = destination / path
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy(path, target)
PY

# Runtime 单独按索引冻结，避免带入未登记的调试文件。
python3 -I "$(dirname -- "$0")/runtime.py" resource/Runtime "$destination/Runtime"
