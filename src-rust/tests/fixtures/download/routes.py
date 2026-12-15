"""生产宿主读取不完整的组件清单时，区分新请求和冻结的历史计划。"""

import json

from download.assets import LABEL
from download.packages import helper
from download.seed import BLOCK, FIRST, read_snapshot, seed_kind


def missing_routes(fx):
    # 三类任务都在原始来源下冻结，停止宿主后再移除活动 API。
    with fx.host() as host:
        jobs = {kind: pause_component(fx, host, kind + '.paused') for kind in LABEL}
    for kind in LABEL:
        remove_route(fx, kind)
    with fx.host() as host:
        for frozen in jobs.items():
            verify_frozen_route(fx, host, frozen)


def pause_component(fx, host, release):
    # 在暂停前至少已有一个可复用的完整分块。
    job = fx.partial(host, release)
    host.value('pause', jobId=job)
    paused = host.phase(job, 'paused')
    assert paused['received'] >= BLOCK
    return job


def remove_route(fx, kind):
    path = fx.root / 'resource' / kind.capitalize() / 'sources.toml'
    prior = read_snapshot(fx.root, kind)['catalog']['payload']
    path.write_text('version=1\n[[sources]]' + path.read_text().split('[[sources]]', 1)[1])
    # 模拟旧宿主留下的同指纹且未过期的目录缓存，不能据此给新任务签发下载。
    seed_kind(fx.binary, fx.home, (kind, prior))
    rows = json.loads(helper(fx, (kind, 'remote')).stdout)
    family = next(item for item in rows if item['id'] == 'fixture')
    assert family['versions'] and not family['installable'] and '[api]' in family['error'], family


def verify_frozen_route(fx, host, task):
    # 用同一族的另一发行版发起新请求，防止误用已暂停的任务号。
    kind, job = task
    release = kind + '.ready'
    failure = host.phase(host.enqueue(release), 'failed')
    assert '[api]' in failure['error'] and not fx.requests(release), failure
    # 只恢复原任务的缺失块；本机收据也不依赖远程目录。
    frozen = kind + '.paused'
    (fx.http / (frozen + '.release')).touch()
    host.value('resume', jobId=job)
    host.phase(job, 'complete')
    assert fx.requests(frozen).count(FIRST) == 1
    fx.installed(frozen, job)
