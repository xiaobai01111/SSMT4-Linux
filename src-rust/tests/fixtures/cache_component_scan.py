"""以生产安装阶段和发布边界验证组件缓存的保护范围。"""

from pathlib import Path
from tempfile import TemporaryDirectory
import json
import sys

from cache_game_scan import scan
from download_center_assets import LABEL, default_asset
from download_center_cut import syscall_cut
from download_center_host import Fixture, Host, ready_socket, serving, until
from download_center_packages import fresh_archive, helper, target
from download_center_recovery import durable
from download_center_seed import seed


def register_external(fixture):
    directory = fixture.home / 'external-cache-fixture'
    directory.mkdir(mode=0o700)
    launcher = directory / 'proton'
    # 导入只检查可执行位。假入口若被运行必须失败，且不能写出目录。
    launcher.write_bytes(b'#!/bin/false\n')
    launcher.chmod(0o700)
    result = helper(fixture, ('proton', 'import', directory))
    assert json.loads(result.stdout) == {'path': str(directory), 'added': True}
    return launcher


def protection_phase(fixture, host, job):
    # 分别读取父任务和传输的落盘阶段，确保探针停住的是安装工人。
    phase, transfer = durable(fixture, job)
    assert transfer == 'completed'
    kind = fixture.job(job)['kind']
    assert fresh_archive(fixture, kind, job).is_file()
    stage = Path(fixture.unpacked()[-1])
    # 路径来自真实解包进程的 cwd，防止只按 "unpack" 名称判断归属。
    assert stage.is_dir() and stage.parent == fixture.folder(job) / LABEL[kind]
    rows = [item for item in scan(host) if item['taskId'] == job]
    # 归档只能有一个业务所有者。组件传输账本不能再生成一个普通下载候选。
    archives = [item for item in rows if item['name'] == 'archive']
    assert len(archives) == 1, rows
    expected = 'RecoveryRequired' if phase == 'publishing' else 'InUse'
    assert archives[0]['state'] == expected, rows
    assert any(item['name'] == 'stage.json' for item in rows), rows
    assert all(item['source'] == 'proton' and not item['selectable'] for item in rows), rows
    return phase


def install_to_boundary(fixture, release):
    asset = default_asset(release)
    installed_path = target(fixture, asset)

    def publishing(call):
        return call.path_at(2, 3) == installed_path

    with syscall_cut('renameat2', publishing, fixture.launch) as (child, reached):
        host = Host(child, ready_socket(child.stdout))
        # 用解包器和实际改名屏障稳定获取两次现场，避免轮询恰好漏掉短发布阶段。
        with fixture.before_extract(host, release) as job:
            phase = protection_phase(fixture, host, job)
            assert phase == 'extracting', phase
        reached()
        assert not installed_path.exists()
        phase = protection_phase(fixture, host, job)
        assert phase == 'publishing', phase
        # 文件系统通知停住的是单次真实改名。重启后由原任务继续完成发布。
        host.crash()
    return job


def check_retirement(fixture, release, job):
    with fixture.host() as host:
        host.phase(job, 'complete')
        fixture.installed(release, job)
        # 读到数据库终态后，回收任务目录可能尚未完成，等宿主真正移除旧缓存。
        until(lambda: not fixture.folder(job).exists())
        assert all(item['taskId'] != job for item in scan(host))


def check_installations(fixture):
    seed(fixture.binary, fixture.home, fixture.http)
    external = register_external(fixture)
    for kind in LABEL:
        release = kind + '.ready'
        job = install_to_boundary(fixture, release)
        check_retirement(fixture, release, job)

    with fixture.host() as host:
        rows = scan(host)
        # 再开宿主时只保留正式登记和外部导入，二者均不应重现为缓存候选。
        assert not any(item['source'] == 'proton' or item['name'] == external.name
                       for item in rows), rows
        assert external.read_bytes() == b'#!/bin/false\n'
    imported = fixture.local('proton')[external.parent.name]
    assert imported['imported'] and imported['path'] == str(external.parent), imported


if __name__ == '__main__':
    with TemporaryDirectory(prefix='component-cache-') as temp:
        base = Path(temp)
        fixture = Fixture(Path(sys.argv[1]).resolve(), base / 'home', base / 'http')
        fixture.http.mkdir(mode=0o700)
        # 回环服务和三个发布宿主只读写本次用例的独立数据根。
        with serving(fixture.http):
            check_installations(fixture)
