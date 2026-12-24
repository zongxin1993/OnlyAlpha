"""运行根包 OnlyAlpha 的源码单测和无外部服务的常规功能测试。"""

import argparse
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests"))
from support import _backend_checks as checks


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    target = parser.add_mutually_exclusive_group()
    target.add_argument("--lib", dest="target", action="store_const", const="lib", help="只运行根库单测")
    target.add_argument("--bin", choices=("OnlyAlpha",), help="只运行可执行程序单测")
    target.add_argument("--test", dest="target", choices=checks.BACKEND_TESTS, help="只运行指定目标的常规功能测试")
    target.add_argument("--list", action="store_true", help="只列出目标和执行范围，不构建")
    parser.add_argument("--case", help="在一个目标内按完整用例名精确选择")
    flags = [arg.partition("=")[0] for arg in sys.argv[1:] if arg.startswith("--")]
    if len(flags) != len(set(flags)):
        parser.error("同一参数不可重复")
    args = parser.parse_args()
    name = "bin" if args.bin else args.target
    if args.case is not None and (not name or not args.case):
        parser.error("--case 需要指定目标和非空的用例全名")
    if args.list:
        print("""--lib 和 --bin OnlyAlpha  根包源码单测
--test cli  当前宿主的 CLI 功能测试
--test preflight  连接前拒绝缺失或非测试库配置
--test storage  执行能力、调度时限和首次认领
数据库、故障注入和发行验收须通过各自专项入口执行。""")
        return 0
    try:
        return checks.run_backend_tests(name, args.case)
    except subprocess.CalledProcessError as error:
        return error.returncode
    except (OSError, ValueError) as error:
        print(f"Backend 测试未完成，{error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
