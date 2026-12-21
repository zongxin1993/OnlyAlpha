"""显式选择发版前的升级和兼容性检查。"""

import argparse
import subprocess
import sys

import _backend_checks as backend


CHECKS = {
    "admission-upgrade": "storage-admission-upgrade",
    "storage-installation": "storage-installation",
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
核实范围仅限上述版本组合。真实部署升级和其他版本组合仍未验证。""")
        return 0
    if sys.argv[1:] != ["--check", args.check, "--linux"]:
        parser.error("请使用 --check <关键点> --linux")
    try:
        return backend.linux_test(CHECKS[args.check])
    except subprocess.CalledProcessError as error:
        return error.returncode
    except backend.STORAGE_ERRORS as error:
        if type(error) is ValueError:
            print(error, file=sys.stderr)
        print("发版检查无法执行", type(error).__name__, file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
