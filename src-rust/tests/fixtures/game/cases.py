"""从私有 socket 驱动生产宿主，通过真实磁盘、数据库与 HTTP 流量观察终态。"""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory
import json
import shutil
import sqlite3
import sys

from support.cut import syscall_cut
from support.host import Fixture, Host, ready_socket, serving, until
from game.directory_import import standalone, with_launcher
from game.directory_update import conflicts, corrected_entry, file_update, integrity, restart_update, sophon_update
from game.failures import altered, locked_target, rejection
from game.maintenance import legacy_verification, maintenance
from game.rules import rules
from game.network import cancel_network_pause, network_recovery
from game.patcher_pak import refuses_bad_member, resumes_mixed_tree
from game.relocation import relocation
from game.seed import ENTRY, FOLDER, GAME, TREE, release_path, seed


def enqueue(host, quality='tree'):
    # 入队回执与终态使用同一个判别字段；不能用版本组件的标识去查游戏。
    row = host.value('enqueueGame', gameId=GAME, channel='cn', quality=quality)
    assert row['kind'] == 'game' and row['gameId'] == GAME and 'releaseId' not in row, row
    return row['jobId']


def installed(fx, job, expected):
    dest = fx.root / 'Game' / job
    # 纯部署允许空 Prefix，但不能为了显示“已安装”偷偷初始化 Wine。
    assert (dest / 'Prefix').is_dir() and not (dest / 'Prefix/drive_c').exists()
    assert (dest / '.ssmt4-game.json').is_file()
    files = {p.relative_to(dest / FOLDER).as_posix(): p.read_bytes() for p in (dest / FOLDER).rglob('*') if p.is_file()}
    assert files == expected, files.keys()
    # 只认正式登记和公共历史，不把缓存里的任务日志当成安装记录。
    assert fx.query('SELECT job_id, folder, entry FROM game_installations WHERE game_id=?', (GAME,)) == (int(job), FOLDER, ENTRY)
    assert fx.query('SELECT kind,release_id,phase FROM install_history WHERE job_id=?', (job,)) == ('game', GAME, 'complete')


def offline(fx, host, job):
    directory = fx.root / 'Game' / job / FOLDER
    moved = directory.rename(directory.with_name('保留原件'))
    # 目录即使通过链接仍然可读，也不能冒用原归属；掉线不能释放同一游戏的唯一安装。
    directory.symlink_to(moved, target_is_directory=True)
    state = host.value('gameStatus', gameId=GAME)
    assert not state['installed']['online'] and state['installed']['jobId'] == job, state
    reply = host.reply('enqueueGame', gameId=GAME, channel='cn', quality='split')
    assert 'value' not in reply or reply['value']['jobId'] == job, reply
    assert not host.value('list', scope='active')['items']


def saved_stages(host, job):
    stages = host.value('get', jobId=job)['stageHistory']
    assert stages[0]['phase'] == 'queued' and stages[-1]['phase'] == 'complete', stages
    assert any(s['phase'] == 'publishing' for s in stages), stages
    assert any(s['progress'] and s['progress']['entries'] > 0 for s in stages), stages


def deploy(fx, quality):
    seed(fx)
    art = fx.root / 'resource/Game' / FOLDER / 'art.png'
    original = art.read_bytes()
    # 缓存、库与未归属的数字目录可以各自独立存在；不能重新认领旧 Prefix。
    sentinel = fx.root / 'Game/42/Prefix/keep'
    sentinel.parent.mkdir(mode=0o700, parents=True)
    sentinel.write_bytes(b'foreign')
    with fx.host() as host:
        # 安装选项、登记和历史都是短读；不应等待另一个连接交还迁移所需的写锁。
        with ExitStack() as resources:
            writer = sqlite3.connect(fx.database)
            resources.callback(writer.close)
            cursor = writer.execute('BEGIN IMMEDIATE')
            resources.callback(cursor.close)
            status = host.value('gameStatus', gameId=GAME)
        assert status['error'] is None, status
        options = status['options']
        # IPC 分开返回显示名称和发布键；未映射的 split 仍然可以下载安装。
        assert options['names'] == {'channels': {'cn': '测试服'}, 'qualities': {'tree': '完整文件'}}
        assert options['default'] == {'channel': 'cn', 'quality': 'tree', 'version': '1.0'}
        assert [r['quality'] for r in options['releases']] == ['tree', 'split']
        job = enqueue(host, quality)
        assert int(job) > 42
        host.phase(job, 'complete')
        installed(fx, job, TREE)
        rows = host.value('list', scope='history')['items']
        assert [(r['jobId'], r['gameId']) for r in rows] == [(job, GAME)], rows
    assert art.read_bytes() == original and sentinel.read_bytes() == b'foreign'
    # 完成态来自配置库及正式目录，手工清缓存不会释放游戏的安装编号。
    shutil.rmtree(fx.root / 'cache')
    with fx.host() as host:
        status = host.value('gameStatus', gameId=GAME)
        assert str(fx.root / 'Game' / job / FOLDER) in json.dumps(status, ensure_ascii=False), status
        installed(fx, job, TREE)
        saved_stages(host, job)
        offline(fx, host, job)


def concurrent_job(host):
    # 同时从两个客户端入队，只允许合并同档选择；选另一个发行包必须冲突。
    with ThreadPoolExecutor(2) as pool:
        jobs = list(pool.map(lambda _: enqueue(host), range(2)))
    job, duplicate = jobs
    assert duplicate == job
    assert 'value' not in host.reply('enqueueGame', gameId=GAME, channel='cn', quality='split')
    return job


def stopped(fx, cancel):
    bodies = seed(fx, gate=True)
    with fx.host() as host:
        job = concurrent_job(host)
        until((fx.http / 'body.reached').exists)
        # 只公布父任务；不能借组件 get、resume 或 cancel 去操作子传输。
        active = host.value('list', scope='active')['items']
        assert [r['jobId'] for r in active] == [job]
        if cancel:
            host.value('cancel', jobId=job)
            host.phase(job, 'cancelled')
            assert not (fx.root / 'Game' / job).exists()
            return
        # paused 是排空写者后的回执，收到后立即强杀而非给后台额外收尾时间。
        host.value('pause', jobId=job)
        host.phase(job, 'paused')
        host.crash()
    (fx.http / 'body.release').touch()
    # 冻结计划绑定所选目标的确切字节；恢复不再读取已撤下的索引或目标。
    source = fx.root / 'resource/Game' / FOLDER
    target = source / release_path('cn', 'tree')
    plan = json.loads((fx.folder(job) / 'plan.json').read_bytes())
    assert plan['targetSha256'] == sha256(target.read_bytes()).hexdigest()
    (source / 'manifests/index.json').unlink()
    target.unlink()
    with fx.host() as host:
        host.phase(job, 'paused')
        # 入口在暂停前已经传完；其请求数可区分复用落盘证明与整树重下。
        before = fx.requests('asset0', method='GET')
        host.value('resume', jobId=job)
        host.phase(job, 'complete')
        installed(fx, job, bodies)
        assert before and before == fx.requests('asset0', method='GET')


def occupied(fx):
    seed(fx, gate=True)
    with fx.host() as host:
        job = enqueue(host)
        until((fx.http / 'body.reached').exists)
        external = fx.home / 'outside'
        # 只在临时 HOME 内做目录换绑，避免失败实现污染外部磁盘。
        external.mkdir(mode=0o700, exist_ok=False)
        (fx.root / 'Game' / job).symlink_to(external, target_is_directory=True)
        (fx.http / 'body.release').touch()
        host.phase(job, 'failed')
        assert list(external.iterdir()) == []
        assert (fx.root / 'Game' / job).is_symlink()
        assert fx.query('SELECT count(*) FROM game_installations') == (0,)


def publish_crash(fx, after):
    seed(fx)
    if after:
        # 错误发生在正式改名而非解包前，不能重新建树或把 SQLITE 错误记成安装失败。
        event = "BEFORE INSERT ON game_installations BEGIN SELECT RAISE(FAIL,'temporary write failure'); END"
        fx.script('CREATE TRIGGER unavailable ' + event)
        with fx.host() as host:
            job = enqueue(host, 'split')
            dest = fx.root / 'Game' / job
            until((dest / '.ssmt4-game.json').is_file)
            ino = dest.stat().st_ino
            host.crash()
        fx.script('DROP TRIGGER unavailable')
    else:
        parent = fx.root / 'Game'
        # 切点过滤目标父目录，传输缓存内部的改名不应命中。
        with syscall_cut('renameat2', lambda call: call.path_at(2, 3).parent == parent, fx.launch) as (child, hit):
            host = Host(child, ready_socket(child.stdout))
            job = enqueue(host, 'split')
            hit()
            dest = parent / job
            assert not dest.exists()
            # 保存 inode 区分原候选改名和重解后一棵看似相同的树。
            ino = (fx.folder(job) / 'candidate').stat().st_ino
            host.crash()
    # 两个切点都只允许补做尚未持久化的步骤，不能再下载或重解包。
    requests = (fx.http / 'requests.jsonl').read_text()
    with fx.host() as host:
        host.phase(job, 'complete')
        installed(fx, job, TREE)
        assert dest.stat().st_ino == ino
    assert (fx.http / 'requests.jsonl').read_text() == requests


if __name__ == '__main__':
    case, exe = sys.argv[1:]
    with TemporaryDirectory(prefix='game-install-') as tmp:
        base = Path(tmp)
        fixture = Fixture(Path(exe).resolve(), base / 'home', base / 'http')
        fixture.http.mkdir(mode=0o700, exist_ok=False)
        with serving(fixture.http):
            # 每个场景使用自己的 HOME；新安装动作不会改变旧夹具的默认发行项。
            cases = {'tree': lambda: deploy(fixture, 'tree'), 'split': lambda: deploy(fixture, 'split'),
                     'pause': lambda: stopped(fixture, False), 'cancel': lambda: stopped(fixture, True),
                     'patcher-pak-resume': lambda: resumes_mixed_tree(fixture, installed),
                     'patcher-pak-bad-member': lambda: refuses_bad_member(fixture),
                     'network-pause': lambda: network_recovery(fixture, installed),
                     'network-cancel': lambda: cancel_network_pause(fixture),
                     'occupied': lambda: occupied(fixture), 'replaced': lambda: altered(fixture),
                     'readonly': lambda: locked_target(fixture), 'space': lambda: rejection(fixture, 'space'),
                     'digest': lambda: rejection(fixture, 'digest'),
                     'external-directory': lambda: standalone(fixture), 'external-launcher': lambda: with_launcher(fixture),
                     'update-files': lambda: file_update(fixture), 'update-sophon': lambda: sophon_update(fixture),
                     'update-conflict': lambda: conflicts(fixture), 'update-restart': lambda: restart_update(fixture),
                     'update-integrity': lambda: integrity(fixture), 'update-corrected': lambda: corrected_entry(fixture),
                     'maintenance': lambda: maintenance(fixture), 'rules': lambda: rules(fixture),
                     'legacy-verify': lambda: legacy_verification(fixture),
                     'relocate': lambda: relocation(fixture),
                     'before-rename': lambda: publish_crash(fixture, False),
                     'after-rename': lambda: publish_crash(fixture, True)}
            cases[case]()
