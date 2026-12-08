"""恢复行分开观察同一安装的两轮本地校验，不能把错误归到旧回执或新登记。"""
from contextlib import closing
import sqlite3
import subprocess

from download.seed import environment
from game.maintenance import install, manage
from game.seed import ENTRY, FOLDER, GAME, TREE, seed
from support.host import until


def run_verify(host, game, job):
    # 受理回执的运行号是本轮轮询的唯一依据，不能从游戏状态推测。
    receipt = host.value('verifyGame', gameId=game, jobId=job)
    assert receipt['phase'] == 'running' and receipt['jobId'] == job, receipt
    args = dict(gameId=game, jobId=job, runId=receipt['runId'])
    result = until(lambda: host.value('gameVerificationStatus', **args), lambda r: r['phase'] != 'running')
    assert result['runId'] == receipt['runId'] and result['jobId'] == job, result
    return args, result


def trusted_head(db, job):
    sql = "SELECT * FROM heads WHERE kind='installed-game' AND key=?"
    return db.execute(sql, (f'{GAME}/{job}',)).fetchone()


def verify_live(fx, host, job):
    # 另有可信恢复头，但游戏文件校验不能写入它或改变业务登记。
    index = fx.root / 'Metadata/index.sqlite3'
    with closing(sqlite3.connect(index.as_uri() + '?mode=ro', uri=True)) as db:
        head = trusted_head(db, job)
        location = fx.query('SELECT * FROM game_installations WHERE game_id=?', (GAME,))
        assert head is not None and location is not None
        passed, ok = run_verify(host, GAME, job)
        assert ok['phase'] == 'complete' and ok['verifiedFiles'] == len(TREE), ok
        target = fx.root / 'Game' / job / FOLDER / ENTRY
        # 保持长度不变，确认报告正文摘要错误而非仅依靠大小判定。
        changed = b'!' * len(target.read_bytes())
        target.write_bytes(changed)
        failed, bad = run_verify(host, GAME, job)
        assert failed['runId'] != passed['runId']
        assert bad['phase'] == 'failed' and bad.get('errorCode') == 'GAME_VERIFY_FILE_MISMATCH', bad
        assert target.read_bytes() == changed and trusted_head(db, job) == head
        assert fx.query('SELECT * FROM game_installations WHERE game_id=?', (GAME,)) == location
        # 后来的失败不覆盖成功回执，成功回执也不能跨游戏查询。
        assert host.value('gameVerificationStatus', **passed) == ok
        assert 'error' in host.reply('gameVerificationStatus', **dict(passed, gameId='another-game'))
    return passed, failed


def verify_receipts(fx):
    seed(fx)
    # 下载宿主不会建立恢复库；先启动一次，让后续受管安装写入实际可信头。
    subprocess.run([fx.binary], cwd=fx.home, env=environment(fx.home), stdin=subprocess.DEVNULL,
                   stdout=subprocess.PIPE, check=True, timeout=15)
    with fx.host() as host:
        job = install(host, 'tree')
        passed, failed = verify_live(fx, host, job)
        removed = manage(host, job, 'uninstallGame')
        assert removed['phase'] == 'complete', removed
        # 注销后旧回执不可查；新登记不能将它们绑定到新一代安装。
        assert 'error' in host.reply('verifyGame', gameId=GAME, jobId=job)
        assert 'error' in host.reply('gameVerificationStatus', **failed)
        replacement = install(host, 'tree')
        assert replacement != job
        assert 'error' in host.reply('verifyGame', gameId=GAME, jobId=job)
        assert 'error' in host.reply('gameVerificationStatus', **dict(passed, jobId=replacement))
        assert host.value('gameStatus', gameId=GAME)['maintenance'] is None
