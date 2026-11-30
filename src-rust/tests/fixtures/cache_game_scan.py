"""安装真实 ZIP 分卷，通过生产宿主查询缓存归属。"""

from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory
import sys

from download_center_host import Fixture, serving, until
from game_install_cases import enqueue, installed
from game_install_seed import TREE, seed


PARTS = ('game.zip.001', 'game.zip.002')
PROCESS = ('game.json', 'plan.json', 'deploy.json', 'request.json', 'transfer.json')
SAVE_NAME = 'cache-fixture.sav'


def durable_plan(fixture, job):
    # 小夹具必须内联保存原始字节，并与当时的成功登记而非当前资源版本一致。
    body, path, digest = fixture.query(
        'SELECT m.plan_bytes,m.plan_path,i.plan_sha256 FROM game_installed_metadata m '
        'JOIN game_installations i USING(job_id) WHERE job_id=?', (job,))
    assert path is None and sha256(body).hexdigest() == digest
    return body


def scan(host):
    operation = host.value('cacheScan')['operationId']
    # 首个回执只确认已受理；后面只读此次扫描完成的快照。
    status = until(lambda: host.value('cacheStatus', operationId=operation),
                   lambda value: value['phase'] != 'scanning')
    assert status['phase'] == 'complete' and not status['issues'], status
    page = host.value('cachePage', scanId=operation, offset=0)
    assert page['next'] is None, page
    return page['items']


def check_entries(items, job):
    archives = [item for item in items if item['name'] in PARTS]
    # 同一分卷不得同时由父任务和下载子任务认领，编号必须是游戏父号。
    assert sorted(item['name'] for item in archives) == list(PARTS), items
    for item in archives:
        assert (item['source'], item['taskId']) == ('game_install', job), item
        assert item['selectable'] and item['state'] in {'Safe', 'Retained'}, item

    # 过程文件已经退役，不应依靠把旧日志隐藏在列表外来通过验收。
    assert not any(item['name'] in PROCESS or item['name'].startswith('retry') for item in items), items
    final_files = {Path(name).name for name in TREE} | {SAVE_NAME}
    assert final_files.isdisjoint(item['name'] for item in items), items


def check_install(fixture):
    seed(fixture)
    with fixture.host() as host:
        job = enqueue(host, 'split')
        host.phase(job, 'complete')
        folder = fixture.folder(job)
        # 完成历史先于过程回收；等到工作副本解绑后再对照扫描与真实目录。
        until(lambda: fixture.retired(job))
        assert not any(p.name in PROCESS or p.match('retry*.json') for p in folder.rglob('*'))
        original = durable_plan(fixture, job)
        save = fixture.root / 'Game' / job / 'Prefix' / SAVE_NAME
        save.write_bytes(b'keep prefix')
        observed = [save]
        observed.extend(folder / '游戏资源/媒体' / name for name in PARTS)
        before = {path: path.read_bytes() for path in observed}

        check_entries(scan(host), job)
        # 扫描不能改动已归档原件、正式安装或可选的原始分卷。
        installed(fixture, job, TREE)
        assert {path: path.read_bytes() for path in observed} == before
        assert durable_plan(fixture, job) == original


if __name__ == '__main__':
    with TemporaryDirectory(prefix='game-cache-') as temp:
        base = Path(temp)
        fixture = Fixture(Path(sys.argv[1]).resolve(), base / 'home', base / 'http')
        fixture.http.mkdir(mode=0o700)
        # 业务宿主和回环服务器均在夹具退出时回收，隔离目录不会被后续用例复用。
        with serving(fixture.http):
            check_install(fixture)
