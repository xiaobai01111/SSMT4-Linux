"""真实宿主接管旧设备号的失败收尾，不重复派发或记日志。"""

import json
from struct import pack

from game.volume_recovery import previous_device
from support.diagnostics import diagnostic_host, diagnostics


def migoto_renumbered(fx):
    # 先让下载宿主为隔离目录签发见证；改号时没有活跃宿主持锁。
    with fx.host():
        pass
    old = previous_device(fx)
    job = '42'
    folder = fx.folder(job)
    folder.mkdir(mode=0o700)
    reason = '外部更新任务缓存已换绑'
    # 模拟父工人已保存失败原因，但在清理和提交历史之前退出。
    identity = list(pack('<QQ', old, folder.stat().st_ino))
    receipt = dict(id=int(job), directory=identity, source='demo', version='v1',
                   phase='cancelling', error=reason, plan=None)
    (folder / 'migoto.json').write_text(json.dumps(receipt))

    with diagnostic_host(fx) as host:
        row = host.phase(job, 'failed')
        assert (row['kind'], row['releaseId'], row['error']) == ('migoto', 'demo:v1', reason)
    events = [event for event in diagnostics(fx, job) if event.get('phase') == 'failed']
    assert [(event['level'], event.get('cause')) for event in events] == [('ERROR', reason)], events
    assert f'任务 {job} ' in events[0]['message']
    # 另一次启动只读已结算回执，不再报告同一终态，也不重新联网。
    with diagnostic_host(fx) as host:
        host.phase(job, 'failed')
    assert not diagnostics(fx, job)
    assert not folder.exists()
