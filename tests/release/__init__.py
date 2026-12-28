"""显式选择发版前的升级、兼容性和 Linux 双映像检查。"""

import argparse
import subprocess
import sys

from support import _backend_checks as backend


CHECKS = {
    "admission-upgrade": ("storage-admission-upgrade", None),
    "storage-installation": ("storage-installation", None),
    "runtime-ab": ("storage-takeover", backend.CAPABILITIES),
    "runtime-ab-business": ("storage-admission", backend.HTTP_PUBLICATION),
}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    selection = parser.add_mutually_exclusive_group(required=True)
    selection.add_argument("--list", action="store_true", help="只列出发版关键点")
    selection.add_argument("--check", choices=CHECKS, help="明确选择一个关键点")
    parser.add_argument("--linux", action="store_true", help="使用已准备的 Linux 配对")
    args = parser.parse_args()
    if args.list:
        if sys.argv[1:] != ["--list"]:
            parser.error("--list 必须单独使用")
        print("""admission-upgrade     在正式受理空间首次启用手工资格，V1 → V2
storage-installation  在独立安装空间复核同一升级，受理参考空间须已启用 V2
两项均须全新 V1、当前源码和隔离配对。核对预置 0098 迁移原件、新建与回滚账本、
权限及安装后的原决定。缺证、重复安装或不受支持的版本必须拒绝。
核实范围仅限上述版本组合。真实部署升级和其他版本组合仍未验证。

runtime-ab           在现货诊断空间核对 Linux A/B 映像、执行能力和安装原件
runtime-ab-business  在独立受理诊断空间联合验证 A/B 的 HTTP、CLI、MCP 业务
双映像检查各自单选，要求已授权的隔离配对，不执行安装或升级。""")
        return 0
    if sys.argv[1:] != ["--check", args.check, "--linux"]:
        parser.error("请使用 --check <关键点> --linux")
    try:
        area, case = CHECKS[args.check]
        if case == backend.HTTP_PUBLICATION:
            from api import check_inventory as check_api
            from mcp import check_inventory as check_mcp

            check_api()
            check_mcp()
        return backend.linux_test(area, {case} if case is not None else None)
    except subprocess.CalledProcessError as error:
        return error.returncode
    except backend.STORAGE_ERRORS as error:
        if type(error) is ValueError:
            print(error, file=sys.stderr)
        print("发版检查无法执行", type(error).__name__, file=sys.stderr)
        return 1
