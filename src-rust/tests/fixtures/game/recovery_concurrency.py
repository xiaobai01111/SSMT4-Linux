"""并发场景共用的真实元数据命令。SQL 只制造外部改动和独立读取已提交的值。"""
import json
import subprocess

from download.seed import environment
from game.seed import GAME


def initialize(fx):
    # 独立进程完成首次迁移，不能借日后参与竞争的宿主初始化业务库。
    subprocess.run([fx.binary], cwd=fx.home, env=environment(fx.home), check=True, capture_output=True, timeout=15)


def command(fx, args, payload=None):
    return subprocess.run([fx.binary, *args], cwd=fx.home, env=environment(fx.home), capture_output=True,
                          input=json.dumps(payload) if payload is not None else None, text=True, timeout=15)


def native(fx, *args, payload=None):
    result = command(fx, args, payload)
    assert result.returncode == 0, (args, result.stderr)
    return json.loads(result.stdout)


def reject_apply(fx, reason):
    args = ('ui-metadata', 'apply')
    result = command(fx, args)
    # 拒绝必须来自业务命令，且不能同时在标准输出上签发成功回执。
    assert result.returncode == 1 and reason in result.stderr and not result.stdout.strip(), (args, result)


def queue(fx, identity, action='restore'):
    report = native(fx, 'ui-metadata', 'check')
    # 历史中可以有同一条目的多个来源；确认只绑定本次报告的可信候选。
    row, = [item for item in report['items'] if (item['kind'], item['key']) == identity and item['source'] == 'trusted']
    assert action in row['actions'], row
    saved = native(fx, 'ui-metadata', 'plan', payload={'reportId': report['reportId'], 'items': [{'id': row['id'], 'action': action}]})
    assert saved['pending'] and saved['planProgress']['phase'] == 'queued', saved['planProgress']
    return saved


def assert_busy(fx):
    before = native(fx, 'ui-metadata', 'status')['planProgress']
    reject_apply(fx, '其他会话仍在使用存储目录')
    # 拒绝之后重读计划，排除只打印错误却更改计划进度的情况。
    after = native(fx, 'ui-metadata', 'status')
    assert before['phase'] == 'queued' and after['pending'] and after['planProgress'] == before, after['planProgress']


def profile_plan(fx):
    native(fx, 'ui-game-profile', 'save', GAME, payload={'info': {'displayName': 'trusted'}})
    # 直接改业务行，避免正常保存把未确认的值录入可信历史。
    with fx.writer() as db, db:
        changed = db.execute('UPDATE game_launch_profiles SET profile=? WHERE game_id=?', (json.dumps({'info': {'displayName': 'confirmed'}}), GAME))
        assert changed.rowcount == 1
    return queue(fx, ('game_launch_profiles', GAME))


def profile_name(fx):
    return fx.query("SELECT json_extract(profile,'$.info.displayName') FROM game_launch_profiles WHERE game_id=?", (GAME,))[0]
