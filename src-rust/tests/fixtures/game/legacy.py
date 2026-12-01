"""用真实发布的原始 inode 和冻结计划创建 V5 成功登记，不用新基线冒充旧安装。"""
from contextlib import closing
import json
import sqlite3

from support.host import until
from game.seed import GAME, encoded


def legacy_install(fx):
    # 正式目录先发布，拦住新元数据首次入库。保留真实部署、下载与成功收据的原始身份。
    with fx.trigger('BEFORE INSERT ON game_installed_metadata'), fx.host() as host:
        job = host.value('enqueueGame', gameId=GAME, channel='cn', quality='tree')['jobId']
        receipt = fx.root / 'Game' / job / '.ssmt4-game.json'
        until(receipt.is_file)
        host.crash()
    # 不允许搭建失败的夹具悄悄退回新版本的成功路径。
    parent = fx.game(job)
    parent.update(phase='complete', settled=True, error=None, received=parent['total'])
    task = fx.folder(job)
    (task / 'game.json').write_bytes(encoded(parent))
    deploy = task / 'deploy.json'
    journal = json.loads(deploy.read_bytes())
    # V5 没有独立校验索引；可验证数据只有当年的冻结原件、部署凭据和正式收据。
    staged = journal.pop('integrity')['staged']['initial']
    (task / staged).unlink(missing_ok=True)
    journal.pop('needs_index')
    deploy.write_bytes(encoded(journal))
    signed = json.loads(receipt.read_bytes())
    columns = ('gameId', 'jobId', 'folder', 'channel', 'quality', 'version', 'entry', 'planSha256')
    with closing(sqlite3.connect(f'file:{fx.database}?mode=rw', uri=True)) as db, db:
        assert db.execute("DELETE FROM download_tasks WHERE job_id=? AND kind='game'", (job,)).rowcount == 1
        # V5 的发布与成功历史同一事务提交，重开后不应再进入下载或部署。
        register = 'INSERT INTO game_installations(game_id,job_id,folder,channel,quality,version,entry,plan_sha256) VALUES(?,?,?,?,?,?,?,?)'
        historic = "INSERT INTO install_history(job_id,kind,release_id,phase,display_name,total_bytes) VALUES(?,'game',?,'complete',?,?)"
        assert db.execute(register, tuple(signed[key] for key in columns)).rowcount == 1
        assert db.execute(historic, (job, GAME, parent['folder'], parent['total'])).rowcount == 1
    return job
