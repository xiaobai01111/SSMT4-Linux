"""通过宿主完成两代真实安装；缓存、登记及游戏文件相互独立地出错时，设置页仍须得到准确结果。"""

import re
import shutil

from download_center_host import until
from game_install_legacy import legacy_install
from game_install_seed import ENTRY, FOLDER, GAME, TREE, seed


def install(host, quality):
    response = host.value('enqueueGame', gameId=GAME, channel='cn', quality=quality)
    job = response['jobId']
    host.phase(job, 'complete')
    return job


def manage(host, job, operation):
    args = dict(gameId=GAME, jobId=job)
    received = host.value(operation, **args)
    assert received['jobId'] == job, received
    assert received['phase'] == 'running', received
    # RPC 接受不代表删除或读盘成功，只有同一任务的最终报告才可显示给用户。
    report = until(lambda: host.value('gameStatus', gameId=GAME)['maintenance'],
                   lambda state: state and state['jobId'] == job and state['phase'] != 'running')
    assert report['action'] == ('verify' if operation == 'verifyGame' else 'uninstall'), report
    return report


def damaged(host, job, game_dir):
    member = '媒体/CursorHi@1.25x.png'
    target = game_dir / member
    # 等长度损坏不能只靠大小或入口状态发现；新增的不在发行清单内的用户文件不参与校验。
    tampered = b'x' * len(TREE[member])
    target.write_bytes(tampered)
    report = manage(host, job, 'verifyGame')
    assert report['phase'] == 'failed' and member in report['error'], report
    # 诊断归属真正执行校验的工人，而不是只确认收到请求的 IPC。
    assert re.search(r' \[诊断 [0-9a-f-]{36}\]$', report['error']), report
    # 校验是只读操作，检测到损坏也不能擅自重新下载或覆盖用户文件。
    assert target.read_bytes() == tampered
    target.write_bytes(TREE[member])
    (game_dir / 'mod.txt').write_text('custom')
    checked = manage(host, job, 'verifyGame')
    assert checked['phase'] == 'complete' and checked['verifiedFiles'] == len(TREE), checked


def maintenance(fx):
    seed(fx)
    with fx.host() as host:
        old = install(host, 'tree')
        assert host.value('clearHistory') is None
    # 关闭宿主后清掉全部缓存，校验依据仍须锚定在成功安装而非最新发布的清单。
    shutil.rmtree(fx.root / 'cache')
    test_uninstall(fx, old)
    test_reinstall(fx, old)


def hidden_receipt(receipt, old):
    assert (receipt['jobId'], receipt['phase'], receipt['historyCleared']) == (old, 'complete', True), receipt


def history_ids(host):
    page = host.value('list', scope='history')
    return [row['jobId'] for row in page['items']]


def assert_uninstalled(host):
    status = host.value('gameStatus', gameId=GAME)
    assert status['installed'] is None, status
    assert status['containerLogs']['available'] is False, status


def test_uninstall(fx, old):
    # 即便入口损坏，也只能基于当前登记和正式收据删除本体；Prefix 始终另行保留。
    folder = fx.root / 'Game' / old
    save = folder / 'Prefix' / 'keep.sav'
    save.write_bytes(b'preserve')
    with fx.host() as host:
        # 清空后的回执仍证明这次安装；重复下单不能启动下载，也不能复活历史。
        receipt = host.value('enqueueGame', gameId=GAME, channel='cn', quality='tree')
        hidden_receipt(receipt, old)
        assert not history_ids(host)
        damaged(host, old, folder / FOLDER)
        (folder / FOLDER / ENTRY).unlink()
        assert manage(host, old, 'uninstallGame')['phase'] == 'complete'
        assert_uninstalled(host)
        assert not (folder / FOLDER).exists()
        assert save.read_bytes() == b'preserve'


def test_reinstall(fx, old):
    # 使用原任务编号的陈旧确认页面不能删除新安装；历史记录也不能复活原安装。
    with fx.host() as host:
        assert_uninstalled(host)
        new = install(host, 'split')
        assert int(new) > int(old)
        refused = host.reply('uninstallGame', gameId=GAME, jobId=old)
        assert 'error' in refused, refused
        # 分卷包的校验基线必须对应解出的正文，而不是下载介质的两个分卷。
        damaged(host, new, fx.root / 'Game' / new / FOLDER)
        receipt = host.value('get', jobId=old)
        hidden_receipt(receipt, old)
        assert history_ids(host) == [new]
        assert (fx.root / 'Game' / old / 'Prefix/keep.sav').read_bytes() == b'preserve'

    # 重开宿主可读取上次完整回执，已接受但缺失终态的操作不能被自动再次执行。
    with fx.host() as host:
        done = host.value('gameStatus', gameId=GAME)['maintenance']
        assert done['phase'] == 'complete' and done['processedFiles'] == len(TREE), done
    fx.script("UPDATE game_maintenance_runs SET report=json_set(report,'$.phase','running','$.verifiedFiles',NULL) "
              "WHERE run_id=(SELECT max(run_id) FROM game_maintenance_runs)")
    with fx.host() as host:
        interrupted = host.value('gameStatus', gameId=GAME)['maintenance']
        assert interrupted['phase'] == 'interrupted' and interrupted['processedFiles'] == len(TREE), interrupted
        assert host.value('gameStatus', gameId=GAME)['installed']['online']


def legacy_verification(fx):
    seed(fx)
    job = legacy_install(fx)
    with fx.host() as host:
        damaged(host, job, fx.root / 'Game' / job / FOLDER)
    shutil.rmtree(fx.root / 'cache')
    with fx.host() as host:
        # 原冻结字节已经归档，清空整个下载缓存也不会丢失 V5 直接安装的校验依据。
        result = manage(host, job, 'verifyGame')
        assert result['phase'] == 'complete' and result['verifiedFiles'] == len(TREE), result
        assert host.value('gameStatus', gameId=GAME)['installed']['online']
