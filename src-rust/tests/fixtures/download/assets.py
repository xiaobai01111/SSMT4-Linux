"""清单模型独立于包内路径；即使多个附件取自同一包，它们的版本身份仍然不同。"""

from dataclasses import dataclass
import platform

LABEL = dict(proton='Proton', dxvk='DXVK', vkd3d='VKD3D')
SOURCES = dict(fixture='Fixture', mirror='Fixture', encoded='兼容 / 版本', **{'fixture-winehq': 'Fixture WineHQ'})
LONG_TAG = '长' * 48


# arch 描述用户选中的附件，不是测试从 PE 头枚举出的架构列表。
@dataclass(frozen=True)
class Asset:
    kind: str
    id: str
    package: str
    tag: str
    family: str = 'fixture'
    arch: str = platform.machine()


def default_asset(release):
    kind = release.split('.')[0]
    return Asset(kind, release, kind, release)


# 用真实上游风格的数字附件 ID 检查跨来源/同标签冲突；其余旧夹具沿用无后缀 URL。
EXTRA = (
    Asset('proton', 'proton.flat', 'flat', 'cachy-xz'),
    Asset('dxvk', 'dxvk.standard', 'standard', 'v2.5'),
    Asset('dxvk', 'dxvk.sarek', 'sarek', '1.14.1'),
    Asset('dxvk', 'dxvk.d7vk', 'd7vk', 'd7vk-1'),
    Asset('dxvk', 'dxvk.remix', 'remix', 'rtx-remix'),
    # 家族源码与误标的自定义来源复用相同正文，仅来源策略与最终错误阶段不同。
    Asset('vkd3d', 'fixture-winehq.100.1', 'winehq', 'v1.14', 'fixture-winehq'),
    Asset('vkd3d', 'vkd3d.mislabeled', 'winehq', 'sources-as-binary'),
    Asset('dxvk', 'dxvk.text', 'text', 'fake-dll'),
    Asset('dxvk', 'dxvk.image', 'not-dll', 'pe-not-dll'),
    Asset('dxvk', 'dxvk.offset', 'offset', 'bad-pe-offset'),
    Asset('dxvk', 'dxvk.link', 'link', 'linked-dll'),
    Asset('dxvk', 'dxvk.ambiguous', 'two-roots', 'multiple-roots'),
    # 同源重传、不同架构与同名的另一来源可以共享标签，不能共享安装身份。
    Asset('dxvk', 'fixture.100.1', 'standard', 'v1'),
    Asset('dxvk', 'fixture.100.2', 'standard', 'v1', arch='fixture-alt'),
    Asset('dxvk', 'mirror.100.1', 'd7vk', 'v1', 'mirror'),
    Asset('dxvk', 'fixture.101.1', 'standard', 'v2'),
    # 特殊显示名必须保留在收据中，实际版本目录才使用安全编码。
    Asset('dxvk', 'encoded.1.1', 'd7vk', '..', 'encoded'),
    Asset('dxvk', 'encoded.1.2', 'd7vk', LONG_TAG, 'encoded'),
)
ASSETS = {asset.id: asset for asset in EXTRA}


def assets(kind):
    # 每类保留原有下载、损坏归档与摘要错误用例，桌面验收可复用同一组 ID。
    for name in ('first', 'queued', 'ready', 'cancel', 'paused', 'bad', 'wrong-digest'):
        yield default_asset(f'{kind}.{name}')
    yield from (asset for asset in EXTRA if asset.kind == kind)


def families(kind):
    # 从实际有版本的来源生成配置，避免孤立清单或不存在的家族掩盖源码策略错误。
    return dict.fromkeys(asset.family for asset in assets(kind))
