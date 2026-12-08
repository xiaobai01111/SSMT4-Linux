"""在对象改名及目录同步的真实系统调用入口暂停独立助手。"""
import re
import signal
import subprocess
import sys
from pathlib import Path

from .cut import syscall_cut

DIGEST = re.compile(r'[0-9a-f]{64}')


def interrupt(boundary, objects, argv):
    original = set(objects.iterdir())
    # 两个停点都只接受本轮出现的摘要名；已有对象被去重后不能触发屏障。
    def new_digest(path):
        return path not in original and DIGEST.fullmatch(path.name)

    def before_publish(call):
        if call.args[4] != 1:  # RENAME_NOREPLACE
            return False
        target = call.path_at(2, 3)
        if target.parent != objects or not new_digest(target):
            return False
        source = call.path_at(0, 1)
        # 改名前必须还有真实暂存文件，正式对象此时并不存在。
        assert source.parent == objects and source.is_file(), source
        assert not target.exists(), target
        return target

    def before_directory_sync(call):
        if call.fd_path(0) != objects:
            return False
        # 目录同步停点要求对象已经改名，不能把准备阶段的同步误认成发布。
        published = [path for path in objects.iterdir() if new_digest(path)]
        if published:
            target, = published
            assert target.is_file(), target
            return target
        return False

    matches = {'renameat2': before_publish, 'fsync': before_directory_sync}[boundary]
    # 直接杀掉已停住的独立进程，让下一次启动去验证持久状态。
    with syscall_cut(boundary, matches, lambda popen: popen(argv, stdout=subprocess.PIPE)) as (child, hit):
        target = hit()
        child.kill()
        stdout, _ = child.communicate(timeout=5)
        assert child.returncode == -signal.SIGKILL, child.returncode
        assert not stdout, '中断的保存不应输出成功快照'
    print(target.name)


if __name__ == '__main__':
    boundary, objects, *argv = sys.argv[1:]
    interrupt(boundary, Path(objects), argv)
