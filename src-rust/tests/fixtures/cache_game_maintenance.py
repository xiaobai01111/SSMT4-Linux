"""实际回收一款游戏的 ZIP 分卷，再用旧式凭据校验和卸载另一款游戏。"""

from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch
import json
import sys

import game_install_seed as game
from cache_auto_clean import contents, finished
from cache_game_scan import durable_plan
from cache_manual_clean import checked_preview, confirm_and_rescan, preview
from cache_resource_scan import helper
from cache_space_scan import allocated, start
from download_center_host import Fixture, serving
from game_install_legacy import legacy_install
from game_install_maintenance import assert_uninstalled, manage

SECOND_ID = 'fixture-cache-archive'
SECOND_FOLDER = '分卷维护夹具'
PARTS = ('第一卷/volume.zip', '第二卷/volume.zip')


def add_archive_game(fixture):
    resources = fixture.root / 'resource/Game'
    # 两款游戏共享本地 HTTP 字节，但交付单、登记和正式本体使用不同的身份。
    targets = [json.loads((resources / game.FOLDER / game.release_path('cn', quality)).read_bytes())
               for quality in ('tree', 'split')]
    # 清单中的不同路径可使用同一个分卷名；原始分卷顺序、摘要和下载正文不变。
    split = targets[1]
    for asset, path in zip(split['assets'], PARTS, strict=True):
        asset['path'] = path
    split['install']['parts'] = list(PARTS)
    with patch.object(game, 'GAME', SECOND_ID):
        game.package(resources / SECOND_FOLDER, [{**target, 'gameId': SECOND_ID} for target in targets])
    # 走正式游戏资源入口登记第二份交付单，保持和下载中心读取同一个库。
    listing = helper(fixture, 'resource-update', 'games')
    assert {game.GAME, SECOND_ID} <= {entry['id'] for entry in listing}, listing


def staged(fixture):
    game.seed(fixture)
    add_archive_game(fixture)
    legacy = legacy_install(fixture)
    with fixture.host() as host:
        archive = host.value('enqueueGame', gameId=SECOND_ID, channel='cn', quality='split')['jobId']
        finished(fixture, host, archive)
    return legacy, archive


def archive_rows(host, scan_id):
    page = host.value('cachePage', scanId=scan_id, offset=0)
    # 同名分卷归入一个展示行，但原始对象都有自己的身份与清理资格。
    assert page['next'] is None, page
    return [row for row in page['items'] if row['name'] == Path(PARTS[0]).name]


def clear_archives(host, archive, media):
    scan_id, status = start(host)
    assert status['phase'] == 'complete', status
    row, = archive_rows(host, scan_id)
    assert (row['source'], row['taskId'], row['selectable'], row['count']) == ('game_install', archive, True, 2), row
    cursor = dict(id=row['id'], offset=0)
    # 聚合展示不授予整组合并删除权；每个分卷仍有独立的预览身份。
    members = host.value('cacheMembers', scanId=scan_id, cursor=cursor)
    first, second = members['items']
    assert members['next'] is None and first['id'] == row['id'] != second['id'], members
    assert [item['allocated'] for item in (first, second)] == [str(allocated(path)) for path in media], members
    assert all(set(item) == {'id', 'allocated'} for item in (first, second)), members
    assert row['allocated'] == row['estimated'] == str(sum(map(allocated, media))), row
    # 代表行可展开，但追加原始成员 ID 只预览、执行这一件。
    draft = preview(host, scan_id, 'selected')
    selected = {**row, **second, 'estimated': second['allocated'], 'count': 1}
    updated = host.value('cachePreviewAdd', previewId=draft['previewId'], ids=[second['id']])
    selection = checked_preview(updated, [selected])
    refreshed, report = confirm_and_rescan(host, (selection, scan_id), (1, 1, 1, 0, 0))
    results = host.value('cacheCleanPage', operationId=report['operationId'], offset=0)
    deleted, = results['items']
    assert (deleted['id'], deleted['outcome']) == (second['id'], 'deleted'), results
    assert media[0].is_file() and not media[1].exists()
    assert 'error' in host.reply('cacheMembers', scanId=scan_id, cursor=cursor)
    clear_remaining(host, refreshed)


def clear_remaining(host, scan_id):
    # 全部未使用继续遍历原始快照，不依赖成员页或上次手动选择。
    row, = archive_rows(host, scan_id)
    assert row['count'] == 1, row
    assert 'error' in host.reply('cacheMembers', scanId=scan_id, cursor=dict(id=row['id'], offset=0))
    page = host.value('cachePage', scanId=scan_id, offset=0, source='game_install')
    # 一并清理可选槽位；前一步仅选择分卷，未授权处理同任务的目录。
    slots = [item for item in page['items'] if item['directory'] and item['selectable']]
    selection = checked_preview(preview(host, scan_id, 'allUnused'), [row, *slots])
    count = 1 + len(slots)
    refreshed, _ = confirm_and_rescan(host, (selection, scan_id), (count, count, count, 0, 0))
    assert not archive_rows(host, refreshed)


def player_files(fixture, slots):
    legacy, archive = slots
    # 两种 Prefix 和用户文档目录各留一份独立存档，用于观察正式卸载的边界。
    personal = fixture.home / 'Documents/game-saves/keep.sav'
    personal.parent.mkdir(mode=0o700, parents=True)
    saves = [legacy / 'Prefix/legacy.sav', archive / 'Prefix/archive.sav', personal]
    for index, path in enumerate(saves):
        body = f'独立存档 {index}'.encode()
        assert path.write_bytes(body) == len(body)
    return contents(saves)


def scenario(fixture):
    legacy, archive = staged(fixture)
    old = fixture.root / 'Game' / legacy
    modern = fixture.root / 'Game' / archive
    old_body, new_body = old / game.FOLDER, modern / SECOND_FOLDER
    saves = player_files(fixture, (old, modern))
    # 对照两代安装的冻结原件，而不把部署日志的残留误当作成功。
    plans = {job: durable_plan(fixture, job) for job in (legacy, archive)}
    official = contents(path / name for path in (old_body, new_body) for name in game.TREE)
    media = [fixture.folder(archive) / '游戏资源' / part for part in PARTS]
    # 旧版只有原冻结计划，没有独立索引；归档成功后不得再依赖 deploy.json。
    with fixture.host() as host:
        assert all(path.is_file() for path in media)
        clear_archives(host, archive, media)
        assert all(not path.exists() for path in media)
        assert {job: durable_plan(fixture, job) for job in plans} == plans
        assert contents(official) == official and contents(saves) == saves
        verified = manage(host, legacy, 'verifyGame')
        assert verified['phase'] == 'complete' and verified['verifiedFiles'] == len(game.TREE), verified
        assert manage(host, legacy, 'uninstallGame')['phase'] == 'complete'
        assert_uninstalled(host)
        assert host.value('gameStatus', gameId=SECOND_ID)['installed']['jobId'] == archive
    # 卸载可以移除指定的本体，不得连带删除同一根的 Prefix 或另一款游戏。
    assert not old_body.exists() and contents(saves) == saves
    assert contents(new_body / name for name in game.TREE) == {new_body / name: body for name, body in game.TREE.items()}


if __name__ == '__main__':
    with TemporaryDirectory(prefix='cache-game-maintenance-') as base:
        root = Path(base)
        with TemporaryDirectory(prefix='http-', dir=root) as http, serving(Path(http)):
            scenario(Fixture(Path(sys.argv[1]).resolve(), root / 'home', Path(http)))
