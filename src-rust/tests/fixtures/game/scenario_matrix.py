"""测试入口的场景选择，与其它夹具复用的安装断言分开。"""
from functools import partial

from game.cases import deploy, enqueue, installed, occupied, publish_crash, stopped
from game.directory_import import standalone, with_launcher
from game.directory_update import conflicts, corrected_entry, file_update, integrity, restart_update, sophon_update
from game.failures import altered, locked_target, rejection
from game.import_access import access_states
from game.install_during_recovery import run as install_during_recovery
from game.maintenance import legacy_verification, maintenance
from game.network import cancel_network_pause, network_recovery
from game.native_import import native_import
from game.patcher_pak import refuses_bad_member, resumes_mixed_tree
from game.recovery_during_install import run as recovery_during_install
from game.recovery_during_uninstall import run as recovery_during_uninstall
from game.recovery_verification import verify_receipts
from game.relocation import relocation
from game import repair
from game.rules import rules
from game.shipped_updates import rejects_ignored_range, run as shipped_updates
from game.uninstall_partial import run as uninstall_partial
from game.volume_recovery import awaiting_wizard


# 这里只固定各场景选项，分发时仍由入口为每轮创建独立 HOME 和 HTTP 服务。
CASES = {
    'tree': partial(deploy, quality='tree'),
    'split': partial(deploy, quality='split'),
    # 分开保留缓存复用、换号恢复及取消，不能把它们归为同一种停机。
    'pause': partial(stopped, cancel=False),
    'cancel': partial(stopped, cancel=True),
    'pause-renumber': partial(stopped, cancel=False, renumber=True),
    'installer-renumber': partial(awaiting_wizard, enqueue=enqueue),
    'patcher-pak-resume': partial(resumes_mixed_tree, installed=installed),
    'patcher-pak-bad-member': refuses_bad_member,
    'network-pause': partial(network_recovery, installed=installed),
    'network-cancel': cancel_network_pause,
    'occupied': occupied,
    'replaced': altered,
    'readonly': locked_target,
    # 空间不足在取正文前失败，摘要错误则必须经真实下载才能发现。
    'space': partial(rejection, case='space'),
    'digest': partial(rejection, case='digest'),
    # 外部目录不由安装宿主管理，更新场景不使用托管安装的入口。
    'external-directory': standalone,
    'external-native': native_import,
    'external-launcher': with_launcher,
    'external-access': access_states,
    'update-files': file_update,
    'update-sophon': sophon_update,
    'update-conflict': conflicts,
    'update-restart': restart_update,
    'update-integrity': integrity,
    'update-corrected': corrected_entry,
    # 发布资源走不同来源，不能只用上面的小型自制发行包代替。
    'update-shipped-games': shipped_updates,
    'update-patcher-pak-ignores-range': rejects_ignored_range,
    'maintenance': maintenance,
    'recovery-verification': verify_receipts,
    'repair-sophon': repair.sophon,
    'repair-packed': repair.packed,
    'repair-overlays': repair.overlays,
    'repair-conflicts': repair.conflicts,
    'repair-retired': repair.retired,
    'repair-restart': repair.restart,
    'repair-publisher': repair.publisher,
    'rules': rules,
    'legacy-verify': legacy_verification,
    'relocate': relocation,
    # 发布改名两侧留下的状态不同：原候选和已发布正文都不能重新解包。
    'before-rename': partial(publish_crash, after=False),
    'after-rename': partial(publish_crash, after=True),
    # 两个方向都验证租约，且卸载递归中断后还要校验同名替代目录。
    'recovery-during-install': recovery_during_install,
    'recovery-during-uninstall': recovery_during_uninstall,
    'install-during-recovery': partial(install_during_recovery, installed=installed),
    'uninstall-partial': uninstall_partial,
}
