"""统一运行 crates/ 下 Rust 库的单元测试、功能测试和文档测试。"""

import argparse
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests"))
from support.libraries import (
    BACKTEST_RUNTIME_CASES, TRADING_GOLDEN, UnitTimings, check_local_inputs,
    clean_environment, run_unit_tests, trading_cases,
)


def main() -> int:
    timing = UnitTimings()
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--linux", action="store_true", help="仅在受控 Linux 构建环境执行")
    selection = parser.add_mutually_exclusive_group()
    selection.add_argument("--package", help="只运行 crates/ 中的一个库，使用完整 Cargo 包名")
    target = parser.add_mutually_exclusive_group()
    target.add_argument("--lib", action="store_true", help="在指定包中只运行库单元测试")
    target.add_argument("--test", help="在指定包中只运行一个 tests/ 功能测试目标")
    target.add_argument("--doc", action="store_true", help="只运行全库或指定包的 Rust 文档测试")
    parser.add_argument("--case", help="精确运行指定包内的一个用例，重名时用 --lib 或 --test 限定目标")
    selection.add_argument("--backtest-input", action="store_true", help="只运行回测输入具名 Runtime 单测")
    selection.add_argument("--completion-diagnostic", action="store_true",
                           help="启用 Runtime 完成诊断特性，验证完成记录的精确编码长度")
    selection.add_argument("--trading-golden", choices=(*TRADING_GOLDEN, "all"),
                           help="只运行指定组的交易黄金单测，all 合并全部组")
    flags = [arg.partition("=")[0] for arg in sys.argv[1:] if arg.startswith("--")]
    if len(set(flags)) != len(flags):
        parser.error("同一参数不可重复")
    args = parser.parse_args()
    if args.package is not None and (not args.package or args.linux):
        parser.error("--package 仅接受非空包名，不能与 --linux 同用")
    if (args.lib or args.test is not None or args.case is not None) and not args.package:
        parser.error("--lib、--test 和 --case 需要 --package")
    if args.doc and (args.case is not None or args.linux or args.backtest_input
                     or args.trading_golden or args.completion_diagnostic):
        parser.error("--doc 只能单独使用或与 --package 同用")
    if args.completion_diagnostic and args.linux:
        parser.error("--completion-diagnostic 仅限本地独立验证")
    if args.test == "" or args.case == "":
        parser.error("测试目标和用例全名不能为空")
    env = clean_environment()
    try:
        check_local_inputs({"ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR"} if args.backtest_input else ())
        if args.linux:
            if sys.argv[-1] != "--linux":
                parser.error("--linux 必须是最后一项")
            from support._backend_checks import linux_test
            if args.backtest_input:
                return linux_test("runtime-input", BACKTEST_RUNTIME_CASES, timing=timing)
            selected = trading_cases(args.trading_golden) if args.trading_golden else None
            return linux_test("unit", selected, timing=timing)
        return run_unit_tests(parser, args, env, timing)
    except subprocess.CalledProcessError as exc:
        return exc.returncode
    except ValueError as exc:
        print(exc, file=sys.stderr)
        return 1
    except OSError as exc:
        print(f"无法构建或运行测试：{exc}", file=sys.stderr)
        return 1
    finally:
        timing.report()


if __name__ == "__main__":
    raise SystemExit(main())
