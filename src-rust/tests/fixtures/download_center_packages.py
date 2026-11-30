"""以公开协议和真实磁盘检查发布结果；不能仅凭宿主返回 complete 判定成功。"""

import json
import os
import subprocess
import tomllib

from typing import NamedTuple

from download_center_archives import mode, packages
from download_center_assets import ASSETS, LABEL, SOURCES, Asset, default_asset
from download_center_seed import environment, seed_link


def helper(fx, request, check=True):
    kind, *args = request
    command = [fx.binary, 'ui-' + kind, *args]
    return subprocess.run(command, cwd=fx.home, env=environment(fx.home), check=check,
                          capture_output=True, timeout=10)


def submit(host, asset):
    # 来源 ID 不必以 kind 开头，因此从版本描述中取类型，而非拆分 release ID。
    return host.value('enqueue', kind=asset.kind, releaseId=asset.id)['jobId']


class Site(NamedTuple):
    # 家族和标签是实际目录分量；只有来源改名用例需要单独给出收据显示名。
    asset: Asset
    family: str
    version: str
    display: str | None = None

    @classmethod
    def direct(cls, asset):
        return cls(asset, SOURCES[asset.family], asset.tag)

    def path(self, fx):
        return fx.root / LABEL[self.asset.kind] / self.family / self.version


def target(fx, asset):
    return Site.direct(asset).path(fx)


def fresh_archive(fx, kind, job):
    # 只在活动任务的传输已绑定后读取；终态通过安装历史和收据独立证明。
    path = fx.folder(job) / 'archive'
    owner = fx.job(job)
    transfer = fx.transfer(job)
    assert (owner['id'], owner['kind'], owner['work_name']) == (int(job), kind, str(job)), owner
    assert transfer['key']['task'] == int(job) and bytes(transfer['path']) == os.fsencode(path), path
    parent = path.parent.stat()
    assert transfer['location'] == [[parent.st_dev, parent.st_ino], list(b'archive')]
    assert transfer['job'] == dict(kind=kind, release_id=owner['release_id'], checksum=owner['release']['checksum'])
    return path


def check_entry(entry, data):
    if isinstance(data, str):
        # 对软链接只比相对目标；若改成复制文件，内容相同也不能通过。
        assert entry.is_symlink() and os.readlink(entry) == data, entry
        return
    assert entry.is_file() and not entry.is_symlink(), entry
    assert entry.read_bytes() == data, entry
    if mode(entry.name) == 0o755:
        permissions = entry.stat().st_mode
        assert permissions & 0o111, entry


def check_tree(actual, asset, marker):
    files = packages()[asset.package].files
    leaves = {p.relative_to(actual).as_posix() for p in actual.rglob('*') if not p.is_dir()}
    # 精确比对普通文件、隐藏配套资源与相对链接；多套一层和扁平化同样应失败。
    assert leaves == set(files) | {marker}, (actual, leaves)
    for name, data in files.items():
        check_entry(actual / name, data)


def check_ledger(fx, receipt, site):
    # 一次查询核对本次签收的安装和同一任务的终态；不能由旧安装或别的成功历史冒充。
    asset = site.asset
    sql = ('SELECT i.package_type,i.family_dir,i.version_dir,i.version,i.family_name,i.family_id,i.arch,'
           'h.phase,h.display_name,h.total_bytes,h.error FROM managed_installations i JOIN install_history h '
           'ON i.install_job=h.job_id AND i.kind=h.kind AND i.release_id=h.release_id '
           'WHERE i.kind=? AND i.release_id=? AND i.install_job=?')
    key = (asset.kind, asset.id)
    assert fx.query('SELECT count(*) FROM managed_installations WHERE kind=? AND release_id=?', key) == (1,)
    observed = fx.query(sql, (*key, receipt['install_job']))
    size = (fx.http / packages()[asset.package].filename).stat().st_size
    assert observed == ('binary', site.family, site.version, asset.tag, receipt['family'], asset.family,
                        asset.arch, 'complete', asset.tag, size, None), observed


def check_install(fx, site, job):
    # 约定的实际路径从测试布局还原，不能信任产品返回的路径再去该处找收据。
    asset = site.asset
    actual = site.path(fx)
    marker = f'.ssmt4-{asset.kind}.toml'
    receipt = dict(id=asset.id, version=asset.tag, family=site.display or SOURCES[asset.family],
                   family_id=asset.family, arch=asset.arch, install_job=int(job),
                   published=dict(family_dir=actual.parent.name, version_dir=actual.name))
    # 完整比较同类收据，包括发布父目录和叶名；再独立核对负载、持久安装与终态历史。
    assert tomllib.loads((actual / marker).read_text()) == receipt, actual
    check_tree(actual, asset, marker)
    check_ledger(fx, receipt, site)
    entry = fx.local(asset.kind)[asset.id]
    # 页面展示原始标签与所选附件架构，而不是编码后的目录分量或扫描 DLL 猜的值。
    expected = dict(path=str(actual), family=receipt['family'], familyId=asset.family, version=asset.tag,
                    packageType='binary', arch=asset.arch, managed=True, imported=False, missing=False)
    assert all(entry.get(k) == v for k, v in expected.items()), entry
    assert not (fx.root / asset.kind / asset.id).exists()
    assert not (fx.home / 'upstream-ran').exists()
    return actual.stat().st_ino


def check_default(fx, release, job):
    return check_install(fx, Site.direct(default_asset(release)), job)


def unregistered(fx, asset):
    sql = 'SELECT install_job FROM managed_installations WHERE kind=? AND release_id=?'
    found = fx.query(sql, (asset.kind, asset.id))
    assert found is None, (asset.id, found)
    assert asset.id not in fx.local(asset.kind), asset.id


def rejected_packages(fx, host):
    for release in ('vkd3d.mislabeled', 'dxvk.text', 'dxvk.image', 'dxvk.offset', 'dxvk.link', 'dxvk.ambiguous'):
        asset = ASSETS[release]
        calls = len(fx.unpacked())
        row = host.phase(submit(host, asset), 'failed')
        # 误标来源能下载也必须真解包、拒绝签收，区别于错误配置导致的预检失败。
        assert row['error'], row
        assert fx.requests(release), release
        assert len(fx.unpacked()) == calls + 1, row
        unregistered(fx, asset)
        assert not target(fx, asset).exists()


def source_listing(fx, asset):
    listings = json.loads(helper(fx, (asset.kind, 'remote')).stdout)
    # 只允许这一个来源只读；不能因为拦住源码而禁用同组件的所有二进制来源。
    family, = [entry for entry in listings if entry['id'] == asset.family]
    assert family['installable'] is False
    assert [v['id'] for v in family['versions']] == [asset.id]
    assert all(entry['installable'] for entry in listings if entry['id'] != asset.family)


def source_policy(fx, host):
    asset = ASSETS['fixture-winehq.100.1']
    source_listing(fx, asset)
    # 绕过前端走原生套接字；源代码策略必须先于任何包体请求和解包。
    calls = fx.unpacked()
    failed = host.phase(submit(host, asset), 'failed')
    assert '源码' in failed['error'], failed
    assert not fx.requests(asset.id)
    assert fx.unpacked() == calls
    unregistered(fx, asset)
    assert not target(fx, asset).exists()


def binary_packages(fx, host):
    # 每种布局都须经历单独下载、解包与持久化，不能手工复制已通过的版本。
    for release in ('proton.ready', 'proton.flat', 'dxvk.ready', 'dxvk.standard', 'dxvk.sarek',
                    'dxvk.d7vk', 'dxvk.remix', 'vkd3d.ready'):
        asset = ASSETS.get(release) or default_asset(release)
        job = submit(host, asset)
        host.phase(job, 'complete')
        check_install(fx, Site.direct(asset), job)


def library_roots(fx):
    for kind, label in LABEL.items():
        # 只公开主数据根下的正式类别库；资源模板和任务缓存都不是安装目录。
        local = json.loads(helper(fx, (kind, 'local')).stdout)
        assert local['directory'] == str(fx.root / label) and local['warnings'] == [], local
        assert not os.path.lexists(fx.root / kind)
        assert not os.path.lexists(fx.root / 'work' / kind)


def package_cases(fx):
    # 独立链接缺少来源字段时，必须从唯一清单命中恢复稳定标识，不能信可改名的显示名。
    seed_link(fx, ASSETS['proton.flat'])
    with fx.host() as host:
        binary_packages(fx, host)
        library_roots(fx)
        source_policy(fx, host)
        rejected_packages(fx, host)
    # 独立 CLI 会自建宿主，其退出码表示观察协议成功；安装结果从末帧判断。
    source = ASSETS['fixture-winehq.100.1']
    seed_link(fx, source)
    frames = helper(fx, (source.kind, 'install', source.id)).stdout.splitlines()
    last = json.loads(frames[-1])
    assert last['phase'] == 'failed' and '源码' in last['error'] and not fx.requests(source.id), last
    unregistered(fx, source)
