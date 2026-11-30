"""真实安装及卸载的名称冲突：未登记的占用不是改名理由，收据也不能单独授权。"""

from hashlib import sha256
import json
import re

from download_center_assets import ASSETS, LONG_TAG
from download_center_packages import Site, check_install, helper, submit, target, unregistered
from download_center_seed import read_snapshot, seed_kind, seed_link

PRIMARY = ASSETS['fixture.100.1']
VARIANT = ASSETS['fixture.100.2']
MIRROR = ASSETS['mirror.100.1']
# 一个后缀消解附件冲突，另一个消解来源冲突，两者不能交换层级。
SIBLINGS = (Site(VARIANT, 'Fixture', 'v1~fixture.100.2'), Site(MIRROR, 'Fixture~mirror', 'v1'))


def install(fx, host, site):
    job = submit(host, site.asset)
    host.phase(job, 'complete')
    check_install(fx, site, job)
    return job


def refused(fx, asset):
    reply = helper(fx, (asset.kind, 'remove', asset.id), check=False)
    assert reply.returncode != 0 and reply.stderr, (asset.id, reply)


def conflict(fx, host, asset):
    # 错误不得在幕后转成按序试名的成功，也不得遗留下一次启动可以误认的意图。
    assert host.phase(submit(host, asset), 'failed')['error']
    unregistered(fx, asset)


def unknown_targets(fx, host):
    asset = ASSETS['dxvk.standard']
    actual = target(fx, asset)
    outside = fx.home / 'unmanaged'
    # 替身必须是测试新建的空目录，不能沿用已有路径。
    outside.mkdir(exist_ok=False)
    actual.parent.parent.mkdir(exist_ok=True)
    # 不能通过家族软链接在用户目录中创建版本，也不能回退到带后缀的新家族。
    actual.parent.symlink_to(outside)
    conflict(fx, host, asset)
    assert actual.parent.is_symlink() and not list(outside.iterdir())
    actual.parent.unlink()
    actual.mkdir(parents=True)
    # 只有旧式收据和个人文件、没有该类负载；不能据此重建登记、卸载或覆盖。
    marker = actual / '.ssmt4-dxvk.toml'
    marker.write_text(f'id="{asset.id}"\nversion="{asset.tag}"\nfamily="Fixture"\n')
    keep = actual / 'my-file'
    keep.write_bytes(b'user')
    conflict(fx, host, asset)
    refused(fx, asset)
    assert marker.is_file() and keep.read_bytes() == b'user'
    assert not list(actual.parent.glob(actual.name + '~*'))
    dangling = ASSETS['dxvk.remix']
    target(fx, dangling).symlink_to(outside / 'absent')
    conflict(fx, host, dangling)
    assert target(fx, dangling).readlink() == outside / 'absent'
    return keep


def encoded_paths(fx, host):
    family = '兼容 %2F 版本'
    encoded = ASSETS['encoded.1.1']
    install(fx, host, Site(encoded, family, '%2E.'))
    # 120 字节限制基于 UTF-8，不可将 3 字节汉字从中截断或把两个标签映为同一路径。
    shortened = '长' * 34 + '~' + sha256(LONG_TAG.encode()).hexdigest()[:16]
    install(fx, host, Site(ASSETS['encoded.1.2'], family, shortened))


def assert_missing(fx, asset, job):
    row = fx.local(asset.kind)[asset.id]
    assert row['managed'] and row['missing'], row
    refused(fx, asset)
    sql = 'SELECT install_job FROM managed_installations WHERE kind=? AND release_id=?'
    assert fx.query(sql, (asset.kind, asset.id)) == (int(job),)


def move(source, destination):
    # 用真实改名制造丢盘或错类收据，而非改写数据库来预设产品结论。
    moved = source.rename(destination)
    assert moved == destination and moved.exists(), destination
    assert not source.exists(), source


def receipt_and_parent_conflicts(fx, job):
    actual = target(fx, PRIMARY)
    marker = actual / '.ssmt4-dxvk.toml'
    wrong_kind = actual / '.ssmt4-proton.toml'
    move(marker, wrong_kind)
    assert_missing(fx, PRIMARY, job)
    move(wrong_kind, marker)
    original = marker.read_text()
    # 就地替换字段，保留 TOML 表边界：错任务号或错发布分量都不能授权删除。
    for field, value in [('install_job', str(int(job) + 1)), ('family_dir', '"wrong-family"'),
                         ('version_dir', '"wrong-version"')]:
        stale, count = re.subn(rf'^{field}\s*=.*$', f'{field} = {value}', original, flags=re.MULTILINE)
        assert count == 1, (field, original)
        marker.write_text(stale)
        assert_missing(fx, PRIMARY, job)
    marker.write_text(original)
    detached = fx.home / 'family-on-another-path'
    move(actual.parent, detached)
    actual.parent.symlink_to(detached)
    assert_missing(fx, PRIMARY, job)
    # 通过链接读取签名内容没有问题，仍须拒绝把链接当作发布根内的真实父级。
    assert marker.read_text() == original
    actual.parent.unlink()
    move(detached, actual.parent)


def remove_damaged(fx, first):
    actual = target(fx, PRIMARY)
    (actual / 'x32/dxgi.dll').unlink()
    (actual / 'x64/d3d11.dll').unlink()
    # 两个入口全坏但收据完整，仍可卸载；下载中心的旧成功绝不能随登记一起删除。
    assert not fx.local('dxvk')[PRIMARY.id]['missing']
    reply = helper(fx, ('dxvk', 'remove', PRIMARY.id))
    assert json.loads(reply.stdout) is None and not actual.exists() and actual.parent.is_dir()
    unregistered(fx, PRIMARY)
    sql = 'SELECT phase FROM install_history WHERE job_id=? AND kind=? AND release_id=?'
    assert fx.query(sql, (first, PRIMARY.kind, PRIMARY.id)) == ('complete',)


def rename_source(fx):
    # 用新活动清单建指纹，再放入相同稳定 ID、不同显示名的离线发布清单。
    manifest = fx.root / 'resource/Dxvk/sources.toml'
    prior = "id='fixture'\nname='Fixture'"
    renamed = 'Fixture Renamed'
    original = manifest.read_text()
    assert original.count(prior) == 1
    previous = read_snapshot(fx.root, 'dxvk')
    catalog = previous['catalog']['payload']
    # 让下一次安装的同一附件确有可用旧链接；改名后不能沿用其冻结的旧显示名。
    seed_link(fx, ASSETS['fixture.101.1'])
    # 这里模拟同版本的用户自定义清单，不伪造资源更新器的发布账本。
    manifest.write_text(original.replace(prior, f"id='fixture'\nname='{renamed}'"))
    family, = [item for item in catalog if item['id'] == 'fixture']
    family['name'] = renamed
    for version in family['versions']:
        version['source'] = renamed
    seed_kind(fx.binary, fx.home, ('dxvk', catalog))
    current = read_snapshot(fx.root, 'dxvk')
    assert current['fingerprint'] != previous['fingerprint'] and not current['links'], current
    return renamed


def offline_remove(fx, site, job):
    asset = site.asset
    # 资源盘不在线时只依赖安装账本和收据；不应重新建立空的来源树。
    resources = fx.root / 'resource'
    move(resources, fx.home / 'offline-resources')
    check_install(fx, site, job)
    assert json.loads(helper(fx, (asset.kind, 'remove', asset.id)).stdout) is None
    assert not site.path(fx).exists() and not resources.exists()
    unregistered(fx, asset)


def ownership(fx):
    with fx.host() as host:
        keep = unknown_targets(fx, host)
        first = install(fx, host, Site.direct(PRIMARY))
        # 记录原始任务号，卸载后重新打开宿主仍须能读到这些兄弟版本的同一份历史。
        others = [install(fx, host, site) for site in SIBLINGS]
        encoded_paths(fx, host)
    receipt_and_parent_conflicts(fx, first)
    remove_damaged(fx, first)
    # 卸载不会改变其余版本路径、收据、内容或下载历史；重装不能沿用旧 job。
    for site, job in zip(SIBLINGS, others, strict=True):
        check_install(fx, site, job)
    with fx.host() as host:
        second = install(fx, host, Site.direct(PRIMARY))
        assert first != second and host.phase(first, 'complete')['jobId'] == first
    display = rename_source(fx)
    with fx.host() as host:
        install(fx, host, Site(ASSETS['fixture.101.1'], 'Fixture', 'v2', display))
        check_install(fx, Site.direct(PRIMARY), second)
    assert keep.read_bytes() == b'user' and not (fx.root / 'DXVK' / display).exists()
    offline_remove(fx, SIBLINGS[1], others[1])
