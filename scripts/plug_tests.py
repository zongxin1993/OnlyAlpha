"""运行 plugs/<插件>/tests/ 下的插件功能测试。"""

import argparse
import subprocess
import sys
from pathlib import Path
from time import monotonic

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests"))
from support.plugins import run_plugin_tests


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, allow_abbrev=False,
        epilog="默认运行离线目标。提供 ONLYALPHA_WASM_CORE_DIR 后一并运行工件测试。",
    )
    parser.add_argument("--package", help="只运行一个插件，使用完整 Cargo 包名")
    parser.add_argument("--test", help="在指定插件内选择一个 Cargo 测试目标")
    parser.add_argument("--case", help="在指定插件内精确运行一个用例，重名时用 --test 限定目标")
    parser.add_argument("--list", action="store_true", help="只列出插件及测试目标，不构建或执行")
    flags = [arg.partition("=")[0] for arg in sys.argv[1:] if arg.startswith("--")]
    if len(flags) != len(set(flags)):
        parser.error("同一参数不可重复")
    args = parser.parse_args()
    if "" in (args.package, args.test, args.case):
        parser.error("包名、测试目标和用例名不能为空")
    if (args.test or args.case) and not args.package:
        parser.error("--test 和 --case 需要 --package")
    if args.list and (args.test or args.case):
        parser.error("--list 只能与 --package 同用")
    started = monotonic()
    try:
        return run_plugin_tests(args)
    except subprocess.CalledProcessError as exc:
        return exc.returncode
    except (ValueError, OSError) as exc:
        print(f"插件测试失败：{exc}", file=sys.stderr)
        return 1
    finally:
        if not args.list:
            print(f"插件测试入口总用时 {monotonic() - started:.3f}s", flush=True)


if __name__ == "__main__":
    raise SystemExit(main())
