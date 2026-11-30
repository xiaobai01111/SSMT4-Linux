#!/usr/bin/env python3
"""只延迟测试解包的起止，不改归档、命令参数、标准输入、详细输出或退出码。"""

from pathlib import Path
import subprocess
import sys
import time


def barrier(home, name):
    # 未要求屏障时直接返回；超时避免遗忘释放的交互测试无限占用库锁。
    deadline = time.monotonic() + 600
    while (home / name).exists():
        if time.monotonic() >= deadline:
            raise TimeoutError(f'解包屏障未释放：{name}')
        time.sleep(.02)


def extract(home):
    # 以实际解包工作树记录调用，跨进程重试与误调用都能逐项核对。
    with (home / 'extract.log').open(mode='a', encoding='utf-8') as log:
        written = log.write(str(Path.cwd()) + '\n')
        if not written:
            raise OSError('未能登记解包工作树')
    barrier(home, 'hold-start')
    real = home / 'bin/real-bsdtar'
    result = subprocess.run([real, *sys.argv[1:]], check=False)
    # 此时所有 x 记录都来自 libarchive；宿主尚不能把本阶段当成发布成功。
    barrier(home, 'hold-extract')
    return result.returncode


if __name__ == '__main__':
    sys.exit(extract(Path.home()))
