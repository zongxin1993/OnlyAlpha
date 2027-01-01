"""各测试入口共用的验证和夹具。"""

import argparse
import subprocess
import sys

THREE_DAY_SHARDS = ("three-day-1", "three-day-2", "three-day-3", "three-day-4")


def run_rust_tests(description, *, functional):
    """共用包选择与错误处理，两个入口只登记本类可执行的目标。"""
    from . import libraries

    parser = argparse.ArgumentParser(description=description, allow_abbrev=False)
    selection = parser.add_mutually_exclusive_group()
    selection.add_argument("--package", help="只运行指定 Cargo 包，根包名为 onlyalpha")
    selection.add_argument("--list", action="store_true", help="列出本入口的范围，不构建或执行")
    parser.add_argument("--linux", action="store_true", help="仅在受控 Linux 环境运行 crates/ 目标")
    parser.add_argument("--case", help="在指定包中按完整用例名精确选择，根包须指定目标")
    target = parser.add_mutually_exclusive_group()
    if functional:
        target.add_argument("--test", help="只运行指定包的一个常规功能测试目标")
        target.add_argument("--doc", action="store_true", help="只运行 crates/ 全部库或指定库的文档测试")
    else:
        target.add_argument("--lib", action="store_true", help="只运行指定包的库单元测试")
        target.add_argument("--bin", choices=("OnlyAlpha",), help="只运行根包的可执行程序单测")
        selection.add_argument("--libraries-only", action="store_true", help="只运行 crates/ 下所有库的单元测试")
        selection.add_argument("--backend-suite", choices=("ordinary", "three-day", *THREE_DAY_SHARDS),
                               help="根包普通单测（含二进制）或逐例限时的三日回测（全部或按名称排序后交错四分组）")
        selection.add_argument("--backtest-input", action="store_true", help="运行回测输入的 Runtime 具名单测")
        selection.add_argument("--completion-diagnostic", action="store_true", help="验证完成记录的精确编码长度")
        selection.add_argument("--usdm-history", nargs=2, metavar=("DIRECTORY", "DAYS"),
                               help="永续五日回归及可选连续回测（5 至 730 天，常规构建对照用 debug-5/30）或核对两年输入（inputs），分片持有基准单独用 slices-5/30/183/365/730")
        selection.add_argument("--trading-golden", choices=(*libraries.TRADING_GOLDEN, "all"),
                               help="只运行指定交易黄金单测，all 合并全部组")
    parser.set_defaults(lib=False, bin=None, test=None, doc=False, backtest_input=False, backend_suite=None,
                        completion_diagnostic=False, trading_golden=None, usdm_history=None)
    flags = [arg.partition("=")[0] for arg in sys.argv[1:] if arg.startswith("--")]
    if len(set(flags)) != len(flags):
        parser.error("同一参数不可重复")
    args = parser.parse_args()
    if not functional and args.libraries_only and len(flags) != 1:
        parser.error("--libraries-only 只能单独使用")
    if args.usdm_history and flags != ["--usdm-history"]:
        parser.error("--usdm-history 只能单独使用")
    if args.backend_suite and flags != ["--backend-suite"]:
        parser.error("--backend-suite 只能单独使用")
    root = args.package == "onlyalpha" or args.usdm_history is not None or args.backend_suite is not None
    run_backend = root or not flags
    if args.linux or args.list or run_backend:
        if sys.version_info < (3, 10):
            parser.error("当前 Backend 工具需要新版 Python，请使用项目指定的 Python 3.12")
        from . import _backend_checks as backend
    if args.list:
        if len(sys.argv) != 2:
            parser.error("--list 只能单独使用")
        if functional:
            print("crates/ 集成测试及 Rust 文档测试，根包 onlyalpha 的常规功能测试目标",
                  ", ".join(backend.BACKEND_TESTS))
        else:
            print("crates/ 各库单元测试，根包 onlyalpha 的 --lib 和 --bin OnlyAlpha 单元测试")
        return 0
    if "" in (args.package, args.case, args.test):
        parser.error("包名、测试目标和用例名不能为空")
    name = "lib" if args.lib else "bin" if args.bin else args.test
    if (name or args.case) and not args.package:
        parser.error("指定目标或用例须同时提供 --package")
    if args.bin and not root:
        parser.error("--bin OnlyAlpha 仅适用于 --package onlyalpha")
    if args.doc and (root or args.case or args.linux):
        parser.error("--doc 只能单独使用或与 crates/ 的 --package 同用")
    if root and args.case and not name:
        parser.error("根包 --case 需要指定具体目标")
    if root and args.test and args.test not in backend.BACKEND_TESTS:
        parser.error("根包只允许常规功能目标 " + ", ".join(backend.BACKEND_TESTS))
    if args.linux and (args.package or args.completion_diagnostic or sys.argv[-1] != "--linux"):
        parser.error("--linux 必须放在末尾，不能与 --package 或 --completion-diagnostic 同用")
    try:
        if args.usdm_history:
            return backend.run_usdm_history(*args.usdm_history)
        if not root:
            timing = libraries.UnitTimings()
            try:
                libraries.check_local_inputs({"ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR"} if args.backtest_input else ())
                if args.linux:
                    if args.backtest_input:
                        return backend.linux_test("runtime-input", libraries.BACKTEST_RUNTIME_CASES, timing=timing)
                    cases = libraries.trading_cases(args.trading_golden) if args.trading_golden else None
                    return backend.linux_test("func" if functional else "unit", cases, timing=timing)
                status = libraries.run_library_suite(
                    parser, args, libraries.clean_environment(), timing, functional=functional,
                )
            finally:
                timing.report()
            if status or not run_backend:
                return status
        return backend.run_backend_tests(name, args.case, functional=functional, unit_suite=args.backend_suite)
    except subprocess.CalledProcessError as error:
        return error.returncode
    except (OSError, ValueError) as error:
        print(f"测试未完成，{error}", file=sys.stderr)
        return 1
