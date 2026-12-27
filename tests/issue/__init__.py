"""按问题选择已知缺陷、故障恢复及必要的正常对照。"""

import argparse
import subprocess
import sys

from support import _backend_checks as f
from .selection import MEMORY_STOP_GROUP, selected_cases


def list_cases():
    from .selection import CACHE_CASES, CACHE_GAPS

    print("""--area offline  离线回归，核对测试调度、工件、隔离和故障处理
--area archive-replay  币安官方归档、市场组件和原生策略装配
--area cli --linux  正式目标上的 CLI 验收，日常快测使用 func_tests.py --package onlyalpha --test cli
--preflight  核对隔离库、权限和连接故障，需要独立预检配置
  --case configured_isolated_databases_pass_backend_preflight  从环境变量或 .env 读取数据库配置，仅运行隔离库正例
--area storage-publication  本机先运行隔离库正例，再核对发布原件缺失和持锁时的查询结果
--area backtest-input  官方行情缺失、错源或内容不符时拒绝，需要 Linux 和冻结原件
--area worker-local  无库调度、子进程回收及末帧核验，按组提供输入
  --group memory-stop  独立监督停验后的进程回收和禁止重启
  退出后取消曾被误隔离，正常汇合后只允许取消收尾
  --case supervision::exit_waits_for_verifier
  --case attempt::lease_expiry_requires_the_same_attempt_and_database_deadline  无库核对原尝试与租约期限
--area storage-admission  丢失提交回执后查回原命令，禁止重复受理，需要 V2
  --case storage_admission_recovers_original_receipt_after_lost_commit_reply
  --case storage_backtest_executes_original_sources_consistently  独立 V2 诊断空间，五种来源分别首次执行
--area storage-takeover  失权、取消和异常退出后核对原尝试及队列，需要 V2
  --case control::storage_takeover_cancels_active_run
  --case attempt::spot_recovery_publishes_original_run  现货发布前断连，原 Run 接管成功后独立冷读
  仅整组可加 --extend-history。实库单例和具名组使用独立诊断空间。
  LEAN #10091 启动失败不能丢失后续作业，见 --group process-faults
  https://github.com/QuantConnect/Lean/issues/10091
--area spot-dependencies 或 --linux-check 仅用于显式诊断
Linux 用例末尾加 --linux。单例用 --case 完整名称，组用 --group。""")
    for area, groups in (("worker-local", f.LOCAL_GROUPS),
                         ("storage-admission", f.ADMISSION_GROUPS),
                         ("storage-takeover", f.TAKEOVER_GROUPS)):
        print(area, "可选组", ", ".join(groups))
    print("storage-takeover 独立诊断用例", *sorted(f.DIAGNOSTICS), sep="\n  ")
    print("--area cache  缓存与状态离线回归，可按组或用例全名选择")
    for group, package, target, name, sources, scope in CACHE_CASES:
        print(f"  --group {group}  {package} {('--test ' + target) if target else '--lib'}")
        print(f"    --case {name}\n    {scope}", *sources, sep="\n    ")
    for source, gap in CACHE_GAPS:
        print(f"  未覆盖  {gap}\n    {source}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    selection = parser.add_mutually_exclusive_group(required=True)
    selection.add_argument("--list", action="store_true", help="只列出回归范围和选择方式")
    selection.add_argument(
        "--area",
        choices=("offline", "cache", "cli", "storage-admission", "storage-takeover", "storage-publication",
                 "backtest-input", "archive-replay", "worker-local", "spot-dependencies"),
        help="明确选择回归或对照范围",
    )
    selection.add_argument("--preflight", action="store_true", help="只核验隔离测试环境")
    selection.add_argument("--linux-check", choices=tuple(f.LINUX_CHECKS), help="在 Linux 目标环境执行固定检查")
    parser.add_argument("--linux", action="store_true", help="验证指定的 Linux 目标二进制")
    selectors = parser.add_mutually_exclusive_group()
    selectors.add_argument("--case", help="局部验证一个完整用例名")
    selectors.add_argument("--group", help="局部验证一个预定义组")
    selectors.add_argument("--extend-history", action="store_true", help="完整接管两批后延长验证")
    flags = [arg.partition("=")[0] for arg in sys.argv[1:] if arg.startswith("--")]
    if len(set(flags)) != len(flags):
        parser.error("同一参数不可重复")
    args = parser.parse_args()
    if args.list:
        if sys.argv[1:] != ["--list"]:
            parser.error("--list 必须单独使用")
        list_cases()
        return 0
    if args.area in ("offline", "cache", "archive-replay", "storage-publication") and args.linux:
        parser.error("该专项不接受额外的目标环境参数")
    if args.group == MEMORY_STOP_GROUP and sys.argv[1:] != ["--area", "worker-local", "--group", MEMORY_STOP_GROUP]:
        parser.error("停验进程监督只接受独立组选择")
    if args.group == f.TREE and sys.argv[1:] != f.TREE_ARGS:
        parser.error("编译进程树只接受完整固定选择")
    if args.group == f.READINESS and sys.argv[1:] != f.READINESS_ARGS:
        parser.error("内存就绪检查只接受完整固定选择")
    if args.group == "stop-channel" and sys.argv[1:] != ["--area", "worker-local", "--group", "stop-channel", "--linux"]:
        parser.error("停验专项只接受完整固定选择")
    if args.linux_check and sys.argv[1:] != ["--linux-check", args.linux_check]:
        parser.error("Linux 构建检查只接受一组固定参数")
    if args.linux and sys.argv[-1] != "--linux":
        parser.error("--linux 必须是最后一项")
    try:
        selected = selected_cases("preflight" if args.preflight else args.area, args.case, args.group)
        if args.preflight and args.linux and selected:
            parser.error("预检单例仅限本机隔离数据库正例，完整预检不得附加 --case")
        if args.extend_history and args.area != "storage-takeover":
            parser.error("延长验证仅限完整接管区域")
    except ValueError as error:
        parser.error(str(error))

    try:
        if args.linux_check or args.linux:
            area = args.linux_check or ("preflight" if args.preflight else args.area)
            return f.linux_test(area, selected, extend=args.extend_history)
        if args.area == "offline":
            from .offline import run_offline
            return run_offline()
        if args.area == "cache":
            from .offline import run_cache
            return run_cache(selected)
        if args.area == "archive-replay":
            from .offline import run_archive_replay
            return run_archive_replay()
        if args.preflight:
            return f.host_preflight(args.case)
        if args.area == "storage-publication":
            return f.host_preflight(f.CONFIGURED_PREFLIGHT, publication=True)
        if args.area == "spot-dependencies":
            parser.error("回测依赖图核验需要 --linux")
        if args.area == "backtest-input":
            parser.error("完整回测输入验收需要 --linux，局部快测可选 unit_tests.py --backtest-input")
        if args.area == "worker-local":
            if args.group == MEMORY_STOP_GROUP:
                return f.run_memory_stop()
            return f.run_worker_local(selected)
        if args.area == "cli":
            parser.error("本机 CLI 快测请使用 func_tests.py --package onlyalpha --test cli")
        parser.error("数据库回归仅允许使用 --linux")
    except subprocess.CalledProcessError as error:
        return error.returncode
    except f.STORAGE_ERRORS as error:
        if type(error) is ValueError:
            print(error, file=sys.stderr)
        print("回归无法执行", type(error).__name__, file=sys.stderr)
        return 1
