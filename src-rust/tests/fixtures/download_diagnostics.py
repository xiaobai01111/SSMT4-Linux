"""通过真实下载宿主的独立诊断流核对持久任务和网络时间线。"""

from contextlib import contextmanager
from functools import partial
import json
import subprocess

from download_center_host import host_lifetime, launch_child
from download_center_seed import environment


@contextmanager
def diagnostic_host(fx):
    env = dict(environment(fx.home), SSMT4_NATIVE_LOG_PIPE='1')
    # 文件随夹具销毁，积压输出也不会像无人读取的 stderr 管道一样阻塞下载工人。
    output = (fx.home / 'native.jsonl').open('wb')
    with output, launch_child(partial(subprocess.Popen, stderr=output), [fx.binary, 'download-center-host'], env) as child:
        try:
            yield from host_lifetime(child)
        finally:
            child.kill()


def diagnostics(fx, job):
    # 任务编号以十进制文本跨越 JSON 边界，避免 JavaScript 整数精度损失。
    rows = (json.loads(line) for line in (fx.home / 'native.jsonl').read_bytes().splitlines())
    return [row for row in rows if row.get('taskId') == job]


def verify_network_log(fx, job, reason):
    events = diagnostics(fx, job)
    retries = [r for r in events if r['event'] == 'retry_scheduled']
    # 首发失败时尚未进行过重试；耗尽后的持久暂停包含同一失败原因。
    assert [r['retryCount'] for r in retries] == [0, 1, 2], retries
    assert all(r['sourceIndex'] == 0 and 'durationMs' in r and 'waitMs' in r for r in retries)
    assert any(r.get('phase') == 'paused' and r.get('cause') == reason for r in events), events
