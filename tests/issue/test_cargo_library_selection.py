from __future__ import annotations

import io
import json
import re
import subprocess
import sys
import tempfile
import threading
from collections import Counter
from contextlib import nullcontext, redirect_stderr, redirect_stdout
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from .offline import reject
from support import _backend_checks as backend
from support import libraries
from support.libraries import (
    WASM_ENTRIES, check_component, check_components, library_batches, library_requirements, library_selection,
    trading_cases,
)


def check_cargo_library_selection():
    root = Path("/source")
    # 组件必须绑定已登记的包、路径和目标。组件不进入 crates 单测。
    component = "onlyalpha-broker-binance-component"
    directory = root / "plugs/onlyalpha-broker-binance/component"
    target = dict(kind=["cdylib", "rlib"], crate_types=["cdylib", "rlib"], test=True,
                  src_path=str(directory / "src/lib.rs"), name=component.replace("-", "_"))
    package = dict(name=component, targets=[target], manifest_path=str(directory / "Cargo.toml"))
    empty = set()
    sample = {"native::test"}
    runtime = "onlyalpha-runtime"
    quick = trading_cases("runtime")[runtime]
    long = trading_cases("runtime-long")[runtime]
    expected_long = {
        "trading::finite_owner::tests::finite_cash_cycles::callback_keeps_500_then_513_closed_cycles_in_one_session",
        "trading::finite_owner::tests::finite_cash_cycles::finite_cash_kernel_measures_1000_2000_4000_trades_in_one_session",
    }
    if (long != expected_long or quick & long or quick | long != trading_cases("all")[runtime]):
        raise ValueError("长期交易用例与日常选择重叠或缺失")
    roots = {runtime, "onlyalpha-wasm-host"}
    if (set(trading_cases("runtime")) != roots or library_batches(roots) != (roots,)
            or library_batches(roots | {"onlyalpha-order"}) != ({"onlyalpha-order"}, roots)
            or library_batches({runtime}) != ({runtime},)):
        raise ValueError("Runtime 快组和全库的构建根包不一致或单包选择扩大")
    kernel = {name: root / "crates" / name.removeprefix("onlyalpha-") for name in trading_cases("all")}
    required = library_requirements(kernel, root, empty, full=False)
    reject("缺少登记", library_requirements, kernel, root, required.keys() - {runtime}, full=True)
    if required.keys() & WASM_ENTRIES.keys():
        raise ValueError("组件登记或单测范围错误")
    with patch.dict(WASM_ENTRIES, {component: directory.relative_to(root)}, clear=True):
        check_components({component: package}, root)
        reject("缺失", check_components, {}, root)
        reject("未登记", check_components, {"other": dict(package, name="other")}, root)
        reject("未登记", check_components, {component: package, "extra": dict(package, name="extra")}, root)
    unit = libraries.LibraryTarget(runtime)
    reject("必需集合为空", library_selection, unit, empty, empty, {})
    reject("缺少必需", library_selection, unit, empty, empty, {runtime: sample})
    reject("被忽略", library_selection, unit, sample, sample, {})
    functional = libraries.LibraryTarget(runtime, "backtest_inputs")
    if library_selection(functional, sample, empty, {runtime: quick}) != sample:
        raise ValueError("功能测试错误套用了单测必需清单")
    mixed = sample | {"ignored"}
    if library_selection(unit, mixed, {"ignored"}, {}, focused=True) != sample:
        raise ValueError("按包选择必须排除非必需的忽略项")
    if library_selection(functional, mixed, {"ignored"}, {}, case="native::test") != sample:
        raise ValueError("无关的忽略项阻断了单例")
    reject("被忽略", library_selection, unit, mixed, {"ignored"}, {}, case="ignored")
    reject("被忽略", library_selection, unit, mixed, {"ignored"}, {runtime: {"ignored"}}, focused=True)
    reject("被忽略", library_selection, functional, mixed, {"ignored"}, {})
    reject("登记不符", check_component, dict(package, manifest_path="/other/Cargo.toml"), root)
    for change in (dict(name="unknown"), dict(kind=["lib"]), dict(crate_types=["lib"]),
                   dict(src_path="/other/src/lib.rs")):
        reject("登记不符", check_component, dict(package, targets=[dict(target, **change)]), root)
    check_library_targets()
    check_cache_selection()
    check_doctests()
    check_linux_library_schedule()


def check_cache_selection():
    """隔离宿主输入和 Cargo 进程，保留参数解析、目标分组、发现及逐例核对。"""
    from . import main, selection

    def invoke(*args):
        with (patch.object(sys, "argv", ["issue_tests.py", *args]),
              redirect_stdout(io.StringIO()) as out, redirect_stderr(io.StringIO())):
            try:
                return main(), out.getvalue()
            except SystemExit as error:
                return error.code, out.getvalue()

    status, listing = invoke("--list")
    if status or "--area cache" not in listing or not selection.CACHE_CASES:
        raise ValueError("专项清单缺少缓存回归")
    for group, package, target, name, sources, scope in selection.CACHE_CASES:
        fields = (group, package, target or "--lib", name, *sources, scope)
        if not sources or any(not text or text not in listing for text in fields):
            raise ValueError(f"缓存回归清单未说明用例来源和证明范围 {name}")
    for source, gap in selection.CACHE_GAPS:
        if source not in listing or not gap or gap not in listing:
            raise ValueError("缓存回归清单未说明覆盖缺口")

    evidence = selection.CACHE_CASES[0][4:]
    cases = (
        ("execution", "onlyalpha-order", "", "fill::repeat", *evidence),
        ("execution", "onlyalpha-order", "", "fill::repeat_after_restore", *evidence),
        ("execution", "onlyalpha-order", "history", "restore", *evidence),
        ("resources", "onlyalpha", "", "worker::release", *evidence),
    )
    unit = ("onlyalpha-order", "--lib")
    history = ("onlyalpha-order", "--test", "history")
    worker = ("onlyalpha", "--lib")
    inventory = {unit: ("fill::repeat", "fill::repeat_after_restore"), history: ("restore",),
                 worker: ("worker::release",)}
    executed = []

    def cargo(argv, **kwargs):
        if "--offline" not in argv or "--locked" not in argv:
            raise ValueError("缓存回归缺少离线锁定构建")
        package = argv[argv.index("-p") + 1]
        key = (package, "--lib") if "--lib" in argv else (package, "--test", argv[argv.index("--test") + 1])
        found = inventory[key]
        if "--list" in argv:
            output = "" if "--ignored" in argv else "".join(f"{name}: test\n" for name in found)
        else:
            selected = tuple(argv[argv.index("--exact") + 1:])
            executed.append((key, selected))
            count = len(selected)
            output = (f"running {count} test{'s' if count != 1 else ''}\n"
                      + "".join(f"test {name} ... ok\n" for name in selected)
                      + f"test result: ok. {count} passed; 0 failed; 0 ignored; 0 measured; "
                        f"{len(found) - count} filtered out; finished in 0.01s\n")
        return subprocess.CompletedProcess(argv, 0, output)

    def root_tests(target, case, *, lib_cases):
        if target != "lib" or case is not None or not lib_cases:
            raise ValueError("根包未使用现有库单测入口")
        executed.append((worker, tuple(sorted(lib_cases))))
        return 0

    with (patch.object(selection, "CACHE_CASES", cases), patch.object(subprocess, "run", cargo),
          patch.object(backend, "run_backend_tests", root_tests),
          patch.object(libraries, "check_local_inputs")):
        for flags, expected in (
            ((), inventory),
            (("--group", "execution"), {unit: inventory[unit], history: inventory[history]}),
            (("--case", "fill::repeat"), {unit: ("fill::repeat",)}),
        ):
            executed.clear()
            if invoke("--area", "cache", *flags)[0] or sorted(executed) != sorted(expected.items()):
                raise ValueError(f"缓存回归扩大、遗漏或重复执行 {flags}")
        executed.clear()
        for flags in (("--case", "fill::rep"), ("--case", ""), ("--group", "unknown"),
                      ("--group", "execution", "--case", "restore"), ("--linux",), ("--extend-history",)):
            if invoke("--area", "cache", *flags)[0] != 2 or executed:
                raise ValueError(f"缓存回归错误接受选择 {flags}")
        with patch.object(selection, "CACHE_CASES", (*cases, ("resources", "onlyalpha", "", "restore", *evidence))):
            if invoke("--area", "cache", "--case", "restore")[0] != 2 or executed:
                raise ValueError("缓存回归错误接受跨目标重名用例")
        for invalid in ((), (*cases, cases[0])):
            with patch.object(selection, "CACHE_CASES", invalid):
                if invoke("--area", "cache")[0] != 2 or executed:
                    raise ValueError("缓存回归错误接受空清单或重复登记")
        with patch.dict(inventory, {unit: ("fill::repeat_after_restore",)}):
            if invoke("--area", "cache", "--case", "fill::repeat")[0] == 0 or executed:
                raise ValueError("缺少选定用例时继续执行缓存回归")


def check_doctests():
    """多个库的 rustdoc 汇总可含空库，但必须逐项兑现发现结果。"""
    case = "crates/a/src/lib.rs - Example (line 3)"
    summary = "passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s"
    empty = f"\nrunning 0 tests\n\ntest result: ok. 0 {summary}\n\n"
    success = f"\nrunning 1 test\ntest {case} - compile fail ... ok\n\ntest result: ok. 1 {summary}\n\n"
    libraries.check_doctest_results(empty + success, {case})
    libraries.check_doctest_results(success.replace(" - compile fail", ""), {case})
    for output in (empty, success + success, success.replace("... ok", "... ignored"),
                   success.replace("1 passed", "2 passed"), success.replace("0 ignored", "1 ignored"),
                   success.replace("line 3", "line 4"), success.split("test result")[0]):
        reject("文档测试", libraries.check_doctest_results, output, {case})
    target = dict(kind=["lib"], test=True, doctest=True)
    args = ({"a": {"targets": [target]}}, {"a"}, {}, libraries.UnitTimings())
    with patch.object(libraries, "libtest_inventory", return_value=(set(), set())), redirect_stdout(io.StringIO()):
        libraries.run_doctests(*args, require_cases=False)
        reject("没有文档测试", libraries.run_doctests, *args, require_cases=True)
    with patch.object(libraries, "libtest_inventory", return_value=({case}, {case})):
        reject("被忽略", libraries.run_doctests, *args, require_cases=False)
    target["doctest"] = False
    reject("未启用", libraries.run_doctests, *args, require_cases=False)


def check_library_targets():
    """同名目标跨库隔离，构建时即按类别选择，混入另一类工件必须拒绝。"""
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory).resolve()
        workspace, records = {}, []
        for name in ("onlyalpha-a", "onlyalpha-b"):
            base = root / "crates" / name
            manifest = base / "Cargo.toml"
            targets = []
            workspace[name] = dict(id=name, name=name, manifest_path=str(manifest), targets=targets)
            for kind, key, source in (("lib", name.replace("-", "_"), "src/lib.rs"),
                                      ("test", "lifecycle", "tests/lifecycle.rs")):
                path = base / source
                path.parent.mkdir(parents=True)
                path.touch()
                target = dict(kind=[kind], name=key, test=True, src_path=str(path),
                              crate_types=["lib" if kind == "lib" else "bin"], doctest=kind == "lib")
                targets.append(target)
                output = root / f"{name}-{key}"
                output.touch()
                records.append(dict(reason="compiler-artifact", package_id=name, manifest_path=str(manifest),
                                    target=target, executable=str(output), profile=dict(test=True), fresh=True))

        def build(rows, *, functional=False):
            def capture(command):
                selected = [flag for flag in command if flag in ("--lib", "--tests", "--test")]
                if selected != (["--test"] if functional else ["--lib"]):
                    raise ValueError("构建选择跨越单元与功能测试边界")
                if functional and command[command.index("--test") + 1] != "lifecycle":
                    raise ValueError("构建了未登记的功能测试目标")
                return "".join(json.dumps(row) + "\n" for row in (*rows, dict(reason="build-finished", success=True)))
            return libraries.library_targets(workspace, set(workspace), capture,
                                             timing=libraries.UnitTimings(), functional=functional)

        units, functions = records[::2], records[1::2]
        for functional, rows, name in ((False, units, ""), (True, functions, "lifecycle")):
            targets = build(rows, functional=functional)
            if {(k.package, k.test) for k in targets} != {(p, name) for p in workspace}:
                raise ValueError("目标类别混入或跨包合并")
            reject("不符", build, records, functional=functional)
            reject("缺少", build, rows[:-1], functional=functional)
            reject("重复", build, rows + rows[-1:], functional=functional)
            reject("不符", build, [rows[0], dict(rows[1], target=rows[0]["target"])], functional=functional)
            reject("重复", build, [rows[0], dict(rows[1], executable=rows[0]["executable"])],
                   functional=functional)
        # 同包两个功能目标重名时，不能先执行第一个匹配项再报告歧义。
        one = {libraries.LibraryTarget("onlyalpha-a", name): (Path(row["executable"]), True)
               for name, row in zip(("lifecycle", "history"), functions)}
        with (patch.object(libraries, "library_targets", return_value=one),
              patch.object(libraries, "libtest_inventory", return_value=({"same"}, set())),
              patch.object(libraries, "run_libtest") as execute, redirect_stdout(io.StringIO())):
            for case, reason in (("same", "重复"), ("sam", "不存在")):
                reject(reason, libraries.run_library_tests, workspace, {"onlyalpha-a"}, {}, None, {},
                       libraries.UnitTimings(), focused=True, case=case, functional=True)
            execute.assert_not_called()
        alias = root / "linked"
        alias.symlink_to(records[-1]["executable"])
        reject("路径", build, [functions[0], dict(functions[1], executable=str(alias))], functional=True)
        check_rust_entries(workspace, records)
        workspace["onlyalpha-a"]["targets"][1]["src_path"] = records[3]["target"]["src_path"]
        reject("tests/", build, functions, functional=True)
        build(units)


def check_rust_entries(workspace, records):
    """同名用例同时存在于库单测与集成目标。通过实际参数解析核对发现和执行边界。"""
    with patch.object(sys, "path", [str(libraries.ROOT / "scripts"), *sys.path]):
        from unit_tests import main as unit
        from func_tests import main as func

    seen = []
    root = ("--package", "onlyalpha")
    package = ("--package", "onlyalpha-a")
    programs = {r["executable"]: r["package_id"] + (".lifecycle" if r["target"]["kind"] == ["test"] else "")
                for r in records}

    def cargo(command, **kwargs):
        if command[:2] == ["cargo", "metadata"]:
            return b"{}"
        rows = [r for r in records if r["package_id"] in command and
                (("--lib" in command and r["target"]["kind"] == ["lib"]) or
                 ("--test" in command and r["target"]["name"] in command))]
        return "".join(json.dumps(row) + "\n" for row in (*rows, dict(reason="build-finished", success=True)))

    def run(command, **kwargs):
        if command[0] == sys.executable:
            if Path(command[2]).name != "func_tests.py" or command[3:] != [*root, "--test", "preflight"]:
                raise ValueError("根包局部预检未走功能测试入口")
            seen.append("preflight")
            return subprocess.CompletedProcess(command, 0)
        name = "doc" if "--doc" in command else programs[command[0]]
        if "--list" in command:
            seen.append((name, "--ignored" in command))
            text = "" if "--ignored" in command else "same: test\n"
        else:
            seen.append(name)
            text = ("running 1 test\ntest same ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; "
                    "0 measured; 0 filtered out; finished in 0.01s\n")
        return subprocess.CompletedProcess(command, 0, text)

    host_type = backend.HostTarget

    def host(name, required, *, local, **profile):
        if not local or tuple(profile.values()) != (False,):
            raise ValueError("常规根包测试不应启用分钟扩窗构建")
        seen.append(name)
        return SimpleNamespace(found=required or {"same"}, run=lambda *a, **kw: 0)

    def linux(area, cases, *, timing):
        seen.append(("linux", area))
        return 0

    def invoke(entry, args, status=0, *, crates=(), backend_targets=()):
        seen.clear()
        with (patch.object(sys, "argv", ["tests", *args]),
              redirect_stdout(io.StringIO()) as out, redirect_stderr(io.StringIO()) as err):
            try:
                actual = entry()
            except SystemExit as error:
                actual = error.code
        expected = Counter((*backend_targets, *crates))
        expected.update((k, ignored) for k in crates for ignored in (False, True))
        if actual != status or Counter(seen) != expected:
            raise ValueError(f"{entry.__module__} {args} 返回 {actual}，目标 {seen}，{err.getvalue()}")
        return out.getvalue()

    with (patch.object(subprocess, "check_output", side_effect=cargo) as build, patch.object(subprocess, "run", run),
          patch.object(libraries, "check_local_inputs"), patch.object(libraries, "library_requirements", return_value={}),
          patch.object(libraries, "workspace_libraries", return_value=(workspace, {}, set(workspace))),
          patch.object(backend, "check_local_inputs"), patch.object(backend, "verification_source_sha256"),
          patch.object(backend, "verify_backend_targets"), patch.object(backend, "backend_output", nullcontext),
          patch.object(backend, "HostTarget", autospec=True, side_effect=host) as builds,
          patch.object(backend, "linux_test", linux)):
        for entry in (unit, func):
            if not invoke(entry, ("--list",)).strip():
                raise ValueError("只读清单为空")
            for args in (("--case", "same"), (*root, "--case", "same"), (*root, "--linux"), ("--list", "--linux")):
                invoke(entry, args, 2)
        for args in (("--doc",), ("--lib",), (*root, "--test", "cli"), (*package, "--test", "lifecycle"),
                     (*package, "--bin", "OnlyAlpha")):
            invoke(unit, args, 2)
        for args in (("--doc", "--linux"), ("--test", "cli"), (*root, "--doc"), (*root, "--test", "api"),
                     (*package, "--lib"), (*root, "--bin", "OnlyAlpha"), ("--backtest-input",),
                     ("--completion-diagnostic",), ("--trading-golden", "runtime")):
            invoke(func, args, 2)
        build.assert_not_called()
        invoke(unit, ("--linux",), backend_targets=(("linux", "unit"),))
        invoke(func, ("--linux",), backend_targets=(("linux", "func"),))
        roots, ordinary = ("lib", "bin"), ("cli", "preflight", "storage")
        invoke(unit, (), crates=tuple(workspace), backend_targets=roots)
        invoke(unit, ("--libraries-only",), crates=tuple(workspace))
        invoke(unit, ("--libraries-only", "--linux"), 2)
        invoke(unit, ("--libraries-only", *root), 2)
        invoke(func, ("--libraries-only",), 2)
        invoke(func, ("--backend-suite", "ordinary"), 2)
        invoke(unit, ("--backend-suite", "three-day", "--linux"), 2)
        invoke(unit, ("--backend-suite", "ordinary", *root), 2)
        invoke(func, (), crates=("onlyalpha-a.lifecycle", "onlyalpha-b.lifecycle", "doc"), backend_targets=ordinary)
        invoke(unit, root, backend_targets=roots)
        invoke(func, root, backend_targets=ordinary)
        invoke(unit, (*root, "--lib"), backend_targets=("lib",))
        invoke(unit, (*root, "--bin", "OnlyAlpha", "--case", "same"), backend_targets=("bin",))
        invoke(func, (*root, "--test", "cli"), backend_targets=("cli",))
        invoke(unit, (*package, "--case", "same"), crates=("onlyalpha-a",))
        invoke(func, (*package, "--case", "same"), crates=("onlyalpha-a.lifecycle",))
        invoke(func, package, crates=("onlyalpha-a.lifecycle", "doc"))
        invoke(func, (*package, "--doc"), crates=("doc",))
        invoke(func, (*package, "--test", "lifecycle"), crates=("onlyalpha-a.lifecycle",))
        check_three_day_dispatch(unit, invoke, builds, host_type)


def check_three_day_dispatch(unit, invoke, builds, host_type):
    """保留实际的根库选择、HostTarget.run、libtest 命令和逐项结果核验。"""
    timed = (
        "admission::research::official_days::three_official_days_keep_one_warmup_and_cross_midnight_labels",
        "admission::strategy::minute::tests::official_three_day_spot_reports_compare_frozen_quantities",
        "admission::strategy::minute::tests::official_three_day_bar_signals_spot",
        "admission::strategy::minute::tests::official_three_day_volume_signals_spot",
        "admission::strategy::minute::tests::official_three_day_reverse_spot",
        "admission::strategy::minute::tests::official_three_day_cross_spot",
        "admission::strategy::minute::tests::official_three_day_relative_spot",
        "admission::strategy::minute::tests::official_three_day_dual_spot",
        "runtime_generation::minute::probe::tests::official_three_day_dual_usdm",
        "admission::strategy::minute::tests::official_three_day_band_return_spot",
        "runtime_generation::minute::probe::tests::official_three_day_band_return_usdm",
        "admission::strategy::minute::tests::official_three_day_channel_spot",
        "runtime_generation::minute::probe::tests::official_three_day_channel_usdm",
        "admission::strategy::minute::tests::official_three_day_ema_risk_spot",
        "admission::strategy::minute::tests::official_three_day_ema_daily_spot",
        "runtime_generation::minute::probe::tests::official_three_day_ema_daily_usdm",
        "admission::strategy::minute::tests::official_three_day_macd_session_spot",
        "runtime_generation::minute::probe::tests::official_three_day_macd_session_usdm",
        "admission::strategy::minute::tests::official_three_day_partial_profit_spot",
        "runtime_generation::minute::probe::tests::official_three_day_partial_profit_usdm",
        "admission::strategy::minute::tests::official_three_day_partial_trailing_spot",
        "runtime_generation::minute::probe::tests::official_three_day_partial_trailing_usdm",
        "admission::strategy::minute::tests::official_three_day_partial_cancel_spot",
        "runtime_generation::minute::probe::tests::official_three_day_partial_cancel_usdm",
        "admission::strategy::minute::tests::official_three_day_partial_ladder_spot",
        "runtime_generation::minute::probe::tests::official_three_day_partial_ladder_usdm",
        "admission::strategy::minute::tests::official_three_day_fixed_risk_reward_spot",
        "runtime_generation::minute::probe::tests::official_three_day_fixed_risk_reward_usdm",
        "admission::strategy::minute::tests::official_three_day_atr_risk_reward_spot",
        "runtime_generation::minute::probe::tests::official_three_day_atr_risk_reward_usdm",
        "admission::strategy::minute::tests::official_three_day_risk_ladder_spot",
        "runtime_generation::minute::probe::tests::official_three_day_risk_ladder_usdm",
        "admission::strategy::minute::tests::official_three_day_risk_staged_spot",
        "runtime_generation::minute::probe::tests::official_three_day_risk_staged_usdm",
        "admission::strategy::minute::tests::official_three_day_risk_profit_lock_spot",
        "runtime_generation::minute::probe::tests::official_three_day_risk_profit_lock_usdm",
        "admission::strategy::minute::tests::official_three_day_risk_trailing_spot",
        "runtime_generation::minute::probe::tests::official_three_day_risk_trailing_usdm",
        "admission::strategy::minute::tests::official_three_day_risk_step_lock_spot",
        "runtime_generation::minute::probe::tests::official_three_day_risk_step_lock_usdm",
        "admission::strategy::minute::tests::official_three_day_risk_giveback_spot",
        "runtime_generation::minute::probe::tests::official_three_day_risk_giveback_usdm",
        "admission::strategy::minute::tests::official_three_day_reentry_cooldown_spot",
        "admission::strategy::minute::tests::official_three_day_reentry_confirm_spot",
        "admission::strategy::minute::tests::official_three_day_reentry_recovery_spot",
        "admission::strategy::minute::tests::official_three_day_reentry_pullback_spot",
        "admission::strategy::minute::tests::official_three_day_size_after_stop_spot",
        "admission::strategy::minute::tests::official_three_day_size_loss_ladder_spot",
        "admission::strategy::minute::tests::official_three_day_size_win_restore_spot",
        "admission::strategy::minute::tests::official_three_day_size_reentry_risk_spot",
        "admission::strategy::minute::tests::official_three_day_drawdown_size_spot",
        "admission::strategy::minute::tests::official_three_day_drawdown_ladder_spot",
        "admission::strategy::minute::tests::official_three_day_drawdown_restore_spot",
        "admission::strategy::minute::tests::official_three_day_drawdown_loss_risk_spot",
        "admission::strategy::minute::tests::official_three_day_drawdown_pause_spot",
        "admission::strategy::minute::tests::official_three_day_drawdown_probe_spot",
        "admission::strategy::minute::tests::official_three_day_drawdown_probe_retry_spot",
        "admission::strategy::minute::tests::official_three_day_drawdown_recovery_spot",
        "admission::strategy::minute::tests::official_three_day_drawdown_reduce_spot",
        "admission::strategy::minute::tests::official_three_day_drawdown_exit_spot",
        "admission::strategy::minute::tests::official_three_day_drawdown_reduce_exit_spot",
        "admission::strategy::minute::tests::official_three_day_drawdown_reduce_ladder_spot",
        "admission::strategy::minute::tests::official_three_day_drawdown_reduce_jump_spot",
        "admission::strategy::minute::tests::official_three_day_drawdown_reduce_ladder_exit_spot",
        "admission::strategy::minute::tests::official_three_day_drawdown_reduce_mixed_spot",
        "admission::strategy::minute::tests::official_three_day_daily_loss_exit_spot",
        "admission::strategy::minute::tests::official_three_day_daily_loss_size_spot",
        "admission::strategy::minute::tests::official_three_day_daily_loss_size_recovery_spot",
        "admission::strategy::minute::tests::official_three_day_daily_drawdown_size_recovery_spot",
        "admission::strategy::minute::tests::official_three_day_daily_loss_size_staged_recovery_spot",
        "admission::strategy::minute::tests::official_three_day_daily_drawdown_size_staged_recovery_spot",
        "admission::strategy::minute::tests::official_three_day_daily_size_retrigger_spot",
        "admission::strategy::minute::tests::official_three_day_daily_size_recovery_mixed_spot",
        "admission::strategy::minute::tests::official_three_day_daily_drawdown_size_spot",
        "admission::strategy::minute::tests::official_three_day_daily_loss_size_ladder_spot",
        "admission::strategy::minute::tests::official_three_day_daily_drawdown_size_ladder_spot",
        "admission::strategy::minute::tests::official_three_day_daily_size_restore_spot",
        "admission::strategy::minute::tests::official_three_day_daily_size_mixed_spot",
        "admission::strategy::minute::tests::official_three_day_daily_loss_reduce_spot",
        "admission::strategy::minute::tests::official_three_day_daily_drawdown_reduce_spot",
        "admission::strategy::minute::tests::official_three_day_daily_loss_reduce_ladder_spot",
        "admission::strategy::minute::tests::official_three_day_daily_drawdown_reduce_ladder_spot",
        "admission::strategy::minute::tests::official_three_day_daily_reduce_exit_spot",
        "admission::strategy::minute::tests::official_three_day_daily_reduce_mixed_spot",
        "admission::strategy::minute::tests::official_three_day_daily_drawdown_exit_spot",
        "admission::strategy::minute::tests::official_three_day_daily_risk_exit_spot",
        "admission::strategy::minute::tests::official_three_day_daily_exit_recovery_spot",
        "admission::strategy::minute::tests::official_three_day_drawdown_exit_recovery_spot",
        "runtime_generation::minute::probe::tests::official_three_day_reentry_cooldown_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_reentry_confirm_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_reentry_recovery_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_reentry_pullback_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_size_after_stop_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_size_loss_ladder_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_size_win_restore_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_size_reentry_risk_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_drawdown_size_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_drawdown_ladder_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_drawdown_restore_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_drawdown_loss_risk_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_drawdown_pause_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_drawdown_probe_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_drawdown_probe_retry_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_drawdown_recovery_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_drawdown_reduce_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_drawdown_exit_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_drawdown_reduce_exit_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_drawdown_reduce_ladder_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_drawdown_reduce_jump_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_drawdown_reduce_ladder_exit_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_drawdown_reduce_mixed_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_loss_exit_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_loss_size_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_loss_size_recovery_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_drawdown_size_recovery_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_loss_size_staged_recovery_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_drawdown_size_staged_recovery_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_size_retrigger_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_size_recovery_mixed_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_drawdown_size_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_loss_size_ladder_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_drawdown_size_ladder_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_size_restore_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_size_mixed_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_loss_reduce_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_drawdown_reduce_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_loss_reduce_ladder_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_drawdown_reduce_ladder_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_reduce_exit_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_reduce_mixed_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_drawdown_exit_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_risk_exit_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_daily_exit_recovery_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_drawdown_exit_recovery_usdm",
        "admission::strategy::minute::tests::official_three_day_risk_progress_spot",
        "runtime_generation::minute::probe::tests::official_three_day_risk_progress_usdm",
        "admission::strategy::minute::tests::official_three_day_risk_progress_staged_spot",
        "runtime_generation::minute::probe::tests::official_three_day_risk_progress_staged_usdm",
        "admission::strategy::minute::tests::official_three_day_risk_stagnation_spot",
        "runtime_generation::minute::probe::tests::official_three_day_risk_stagnation_usdm",
        "admission::strategy::minute::tests::official_three_day_risk_partial_timeout_spot",
        "runtime_generation::minute::probe::tests::official_three_day_risk_partial_timeout_usdm",
        "admission::strategy::minute::tests::official_three_day_partial_staged_spot",
        "runtime_generation::minute::probe::tests::official_three_day_partial_staged_usdm",
        "admission::strategy::minute::tests::official_three_day_partial_jump_spot",
        "runtime_generation::minute::probe::tests::official_three_day_partial_jump_usdm",
        "admission::strategy::minute::tests::official_three_day_partial_second_cancel_spot",
        "runtime_generation::minute::probe::tests::official_three_day_partial_second_cancel_usdm",
        "admission::strategy::minute::tests::official_three_day_partial_terminal_spot",
        "runtime_generation::minute::probe::tests::official_three_day_partial_terminal_usdm",
        "admission::strategy::minute::tests::official_three_day_daily_loss_spot",
        "runtime_generation::minute::probe::tests::official_three_day_daily_loss_usdm",
        "admission::strategy::minute::tests::official_three_day_daily_drawdown_spot",
        "runtime_generation::minute::probe::tests::official_three_day_daily_drawdown_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_ema_risk_usdm",
        "admission::strategy::minute::tests::official_three_day_macd_protected_spot",
        "runtime_generation::minute::probe::tests::official_three_day_macd_protected_usdm",
        "admission::strategy::minute::tests::official_three_day_reentry_atr_spot",
        "runtime_generation::minute::probe::tests::official_three_day_reentry_atr_usdm",
        "admission::strategy::minute::tests::official_three_day_breakout_risk_spot",
        "runtime_generation::minute::probe::tests::official_three_day_breakout_risk_usdm",
        "admission::strategy::minute::tests::official_three_day_ema_trend_spot",
        "runtime_generation::minute::probe::tests::official_three_day_ema_trend_usdm",
        "admission::strategy::minute::tests::official_three_day_macd_trend_spot",
        "runtime_generation::minute::probe::tests::official_three_day_macd_trend_usdm",
        "admission::strategy::minute::tests::official_three_day_reentry_spot",
        "runtime_generation::minute::probe::tests::official_three_day_reentry_usdm",
        "admission::strategy::minute::tests::official_three_day_breakout_spot",
        "runtime_generation::minute::probe::tests::official_three_day_breakout_usdm",
        "admission::strategy::minute::tests::official_three_day_cross_trail_spot",
        "runtime_generation::minute::probe::tests::official_three_day_cross_trail_usdm",
        "admission::strategy::minute::tests::official_three_day_cooldown_spot",
        "runtime_generation::minute::probe::tests::official_three_day_cooldown_usdm",
        "admission::strategy::minute::tests::official_three_day_timeout_spot",
        "admission::strategy::minute::tests::official_three_day_window_cancel_spot",
        "runtime_generation::minute::probe::tests::official_three_day_window_cancel_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_timeout_usdm",
        "admission::strategy::minute::tests::official_three_day_cancel_entry_spot",
        "runtime_generation::minute::probe::tests::official_three_day_cancel_entry_usdm",
        "admission::strategy::minute::tests::official_three_day_holding_spot",
        "runtime_generation::minute::probe::tests::official_three_day_holding_usdm",
        "admission::strategy::minute::tests::official_three_day_stop_spot",
        "runtime_generation::minute::probe::tests::official_three_day_stop_usdm",
        "admission::strategy::minute::tests::official_three_day_profit_spot",
        "runtime_generation::minute::probe::tests::official_three_day_profit_usdm",
        "admission::strategy::minute::tests::official_three_day_bands_spot",
        "runtime_generation::minute::probe::tests::official_three_day_bands_usdm",
        "admission::strategy::minute::tests::official_three_day_rule_block_spot",
        "runtime_generation::minute::probe::tests::official_three_day_rule_block_usdm",
        "admission::strategy::minute::tests::official_three_day_timed_expiry_spot",
        "runtime_generation::minute::probe::tests::official_three_day_timed_expiry_usdm",
        "admission::strategy::minute::tests::official_three_day_insufficient_spot",
        "runtime_generation::minute::probe::tests::official_three_day_insufficient_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_relative_usdm",
        "admission::strategy::minute::tests::official_three_day_macd_spot",
        "runtime_generation::minute::probe::tests::official_three_day_macd_usdm",
        "admission::strategy::minute::tests::official_three_day_threshold_spot",
        "admission::strategy::minute::tests::official_three_day_price_signals_spot",
        "admission::strategy::minute::tests::official_three_day_weighted_spot",
        "runtime_generation::minute::probe::tests::official_three_day_bar_signals_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_volume_signals_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_reverse_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_cross_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_threshold_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_price_signals_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_weighted_usdm",
        "runtime_generation::minute::probe::tests::official_three_day_weighted_usdm_expires_unfilled_buy",
    )
    ordinary = ("ordinary", "same")
    found = set(ordinary + timed)
    args = ("--package", "onlyalpha", "--lib")
    trace = []
    clock = 0

    def verify(*, final=False):
        nonlocal clock
        trace.append(("verify", final))
        clock += 90  # 工件核对耗时不计入单项回测。

    def build(name, required, *, local, **profile):
        if name not in ("lib", "bin") or required is not None or not local:
            raise ValueError("单测组必须构建本机根包")
        trace.append(("build", tuple(profile.values())))
        target = host_type.__new__(host_type)
        target.name, target.path, target.verify = name, Path(f"root-{name}"), verify
        target.found = found.copy() if name == "lib" else {"bin-only"}
        return target

    def run(command, *, timeout, **kwargs):
        nonlocal clock
        names = tuple(command[command.index("--exact") + 1:])
        trace.append(("run", names, timeout))
        if "--test-threads=1" not in command or kwargs["env"] != {"RUST_TEST_THREADS": "1"}:
            raise ValueError("三日单测必须隔离并保留单线程")
        if timeout is not None and failure == "expired":
            raise subprocess.TimeoutExpired(command, timeout)
        clock += 61 if timeout is None or failure == "late" else 60
        count = len(names)
        total = 1 if names == ("bin-only",) else len(found)
        output = (f"running {count} test{'s' if count != 1 else ''}\n"
                  + "".join(f"test {name} ... ok\n" for name in names)
                  + f"test result: ok. {count} passed; 0 failed; 0 ignored; 0 measured; "
                    f"{total - count} filtered out; finished in 0.01s\n")
        return subprocess.CompletedProcess(command, 0, output)

    def batch(names, limit):
        return [("verify", False), ("run", names, limit), ("verify", True)]

    regular = [("build", (False,)), *batch(ordinary, None)]
    optimized = ("build", (True,))
    single = ("--case", timed[0])
    first = [optimized, *batch((timed[0],), 60)]
    complete = [*regular, optimized]
    for name in sorted(timed):
        complete.extend(batch((name,), 60))
    builds.side_effect = build
    with (patch.object(subprocess, "run", run), patch.object(backend, "time", SimpleNamespace(monotonic=lambda: clock))):
        failure = None
        invoke(unit, ("--backend-suite", "three-day"))
        if trace != complete[len(regular):]:
            raise ValueError("三日组必须逐项限时且仅运行登记用例")
        shards = ("three-day-1", "three-day-2", "three-day-3", "three-day-4")
        for start, group in enumerate(shards):
            trace.clear()
            invoke(unit, ("--backend-suite", group))
            expected = [optimized]
            for name in sorted(timed)[start::len(shards)]:
                expected.extend(batch((name,), 60))
            if trace != expected:
                raise ValueError("并行分组必须保留清单顺序、逐项限时和工件核对")
        trace.clear()
        invoke(unit, ("--backend-suite", "ordinary"))
        if trace != [*regular, ("build", (False,)), *batch(("bin-only",), None)]:
            raise ValueError("普通组必须包含其余根库用例和二进制单测")
        found.remove(timed[-1])
        for group in ("ordinary", "three-day", *shards):
            trace.clear()
            invoke(unit, ("--backend-suite", group), 1)
            if any(item[0] == "run" for item in trace):
                raise ValueError("缺少登记回测时不能执行不完整的分组")
        found.add(timed[-1])
        for flags, failure, expected in (
            (single, None, first),
            (single, "expired", first),
            (single, "late", first),
            ((), None, complete),
            ((), "expired", [*regular, *first]),
        ):
            trace.clear()
            invoke(unit, (*args, *flags), 124 if failure else 0)
            if trace != expected:
                raise ValueError(f"根库回测分派、超时或工件复核不符 {flags} {failure} {trace}")


def check_linux_library_schedule():
    """保留真实发现、选择、调度和逐例核对，只替换构建来源和外部进程。"""
    # 普通字典序会先派发 calculation 与 order，Runtime 无法进入首批。
    runtime, other, last = "onlyalpha-runtime", "onlyalpha-calculation", "onlyalpha-order"
    host = "onlyalpha-wasm-host"
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory).resolve()
        contracts = root / "contracts/wasm"
        contracts.mkdir(parents=True)
        workspace, targets = {}, {}
        for name in (runtime, other, last, host):
            path = root / name
            path.write_bytes(name.encode())
            path.chmod(0o700)
            targets[name] = (path, True)
            workspace[name] = {"manifest_path": f"/source/crates/{name}/Cargo.toml"}
        build = SimpleNamespace(
            source=root, root=Path("/source"), target=root, batch=root, output=root / "out", container=True,
            artifact=lambda path: path, verify=lambda: None,
            libraries=lambda: (workspace, {}, set(workspace)),
        )
        with patch.object(backend, "library_requirements", return_value={host: {"b"}}), patch.object(
            backend, "library_targets", side_effect=lambda _, packages, *a, **kw: {
                libraries.LibraryTarget(k): targets[k] for k in packages
            }
        ):
            _exercise_linux_units(build, None, runtime, other, last)
            sibling = libraries.LibraryTarget(runtime, "history")
            program = root / str(sibling)
            program.write_bytes(b"history")
            program.chmod(0o700)
            mixed = {libraries.LibraryTarget(k): v for k, v in targets.items()}
            mixed[sibling] = (program, False)
            with patch.object(backend, "library_targets", return_value=mixed):
                for functional in (False, True):
                    reject("类别", backend.LinuxBuild.units, build, None, functional=functional)
            integrations = {sibling: (program, False)}
            for name in workspace:
                key = libraries.LibraryTarget(name, "execution")
                path = root / str(key)
                path.write_bytes(str(key).encode())
                path.chmod(0o700)
                integrations[key] = (path, False)
            with patch.object(backend, "library_targets", return_value=integrations):
                _exercise_linux_units(build, None, runtime, other, last, sibling=str(sibling))
            _exercise_linux_units(build, {runtime: {"a"}, host: {"b"}}, runtime, host, None)
            _exercise_linux_units(build, {runtime: {"a"}}, runtime, None, None)
            for fault in ("exit", "exception", "changed", "missing", "duplicate", "summary", "unexpected",
                          "ignored", "queued", "early", "invalid-stderr"):
                _exercise_linux_units(build, None, runtime, other, last, fault)
            for stage in ("wait", "submit", "registration", "read", "stdout", "stderr", "result", "verify"):
                _stop_linux_units(build, stage)
            build.container = False
            _exercise_linux_units(build, {runtime: {"a"}, other: {"b"}}, runtime, other, None)


def _stop_linux_units(build, stage):
    """派发、等待或核对时中断，先收齐结果，再抛出原异常。"""
    count = 1 if stage in ("submit", "registration") else 2
    collecting = stage in ("read", "stdout", "stderr", "result", "verify")
    ready = threading.Barrier(count if collecting else count + 1, timeout=5)
    original_wait, original_submit = backend.wait, backend.ThreadPoolExecutor.submit
    original_verify, original_read = backend.LinuxProgram.verify, Path.read_text
    original_result = backend.named_result
    failure = RuntimeError("无法再启动线程") if stage == "submit" else KeyboardInterrupt()
    owner = threading.current_thread()
    started, verified, checked = [], [], []
    triggered = False
    fast = "onlyalpha-calculation"

    class InterruptLog(io.StringIO):
        def flush(self):
            super().flush()
            if stage in ("stdout", "stderr") and f"[{fast} {stage}]" in self.getvalue():
                trigger()

    out, err = InterruptLog(), InterruptLog()
    queued = threading.Event()
    released = threading.Event()

    class Registration(threading.Event):
        def wait(self, timeout=5):
            queued.set()
            if not super().wait(timeout):
                raise AssertionError("中断后未释放登记屏障")
            released.set()
            return True

    def trigger():
        nonlocal triggered
        if not triggered:
            triggered = True
            raise failure

    def read(path, *args, **kwargs):
        if stage == "read" and path.name == fast + ".stdout":
            trigger()
        return original_read(path, *args, **kwargs)

    def result(stdout, code, expected, found):
        if stage == "result" and code == 0:
            trigger()
        status = original_result(stdout, code, expected, found)
        checked.append(status)
        return status

    def verify(program):
        if started and threading.current_thread() is owner:
            if stage == "verify" and program.executable.name == fast:
                trigger()
            verified.append(program.executable.name)
        original_verify(program)

    def launch(argv, **kwargs):
        stop = threading.Event()
        name = Path(argv[argv.index("--entrypoint") + 1]).name

        def wait():
            started.append(name)
            if stage == "registration" and name == fast:
                # 旧实现允许未登记的第二库抢先启动。
                queued.set()
                return 0
            ready.wait()
            if collecting and name == fast:
                kwargs["stdout"].write(b"running 2 tests\ntest a ... ok\ntest b ... ok\n"
                                       b"test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; "
                                       b"0 filtered out; finished in 0.01s\n")
                return 0
            if not stop.wait(5):
                raise AssertionError("未停止在途库")
            return -15

        return SimpleNamespace(args=argv, wait=wait, terminate=stop.set)

    def interrupt(running, **kwargs):
        if stage == "wait" and not triggered:
            ready.wait()
            trigger()
        return original_wait(running, **kwargs)

    def discover(argv, **kwargs):
        return subprocess.CompletedProcess(argv, 0, "" if "--ignored" in argv else "a: test\nb: test\n")

    submitted = 0

    def submit(pool, *args):
        nonlocal submitted
        submitted += 1
        if stage == "submit" and submitted == 2:
            ready.wait()
            trigger()
        if stage == "registration" and submitted == 2:
            ready.wait()
            # 真正入队后，让工作线程先走到启动屏障，再中断尚未返回的 submit。
            args[0].__self__.registered = Registration()
            original_submit(pool, *args)
            if not queued.wait(5):
                raise AssertionError("未重现提交与登记之间的窗口")
            trigger()
        return original_submit(pool, *args)

    with (patch.object(backend.ThreadPoolExecutor, "submit", submit), patch.object(backend, "wait", interrupt),
          patch.object(backend.LinuxProgram, "verify", verify), patch.object(Path, "read_text", read),
          patch.object(backend, "named_result", result),
          patch.object(subprocess, "run", discover), patch.object(subprocess, "Popen", launch),
          redirect_stdout(out), redirect_stderr(err)):
        try:
            backend.LinuxBuild.units(build, None)
        except type(failure) as exc:
            if (exc is not failure or len(started) != count or sorted(verified) != sorted(started)
                    or (stage == "registration" and not released.is_set())
                    or checked.count(0) != int(collecting) or checked.count(-15) != count - int(collecting)
                    or err.getvalue().count(f"[{fast} stderr]") != int(fast in started)
                    or out.getvalue().count("退出 -15") != count - int(collecting)
                    or out.getvalue().count("退出 0") != int(collecting)
                    or out.getvalue().count("test result:") != int(collecting)):
                raise ValueError(f"{stage} 中断后在途库未全部回收、复核并唯一报告")
        else:
            raise ValueError("中断被吞掉")


def _exercise_linux_units(build, selected, runtime, other, last, fault=None, *, sibling=None):
    planned = set(selected or build.libraries()[2])
    if sibling:
        planned = {name + ".execution" for name in planned} | {sibling}
        runtime, other, last = (name + ".execution" for name in (runtime, other, last))
    pair = threading.Barrier(2, timeout=5)
    release = threading.Event()
    guard = threading.Lock()
    started, finished, lists = [], [], []
    temp_dirs = set()

    class DiagnosticLog(io.StringIO):
        def write(self, text):
            if (fault == "early" and f"[{runtime} stderr]" in text) or (fault == "queued" and last in text):
                release.set()
            return super().write(text)

    out, err = io.StringIO(), DiagnosticLog()
    logs = {}

    def invoke(argv, **kwargs):
        executable = Path(argv[argv.index("--entrypoint") + 1] if build.container else argv[0])
        name = executable.name
        if "--list" in argv:
            ignored = "--ignored" in argv
            lists.append((name, ignored))
            if ignored and fault == "ignored" and name == "onlyalpha-wasm-host":
                return subprocess.CompletedProcess(argv, 0, "b: test\n")
            return subprocess.CompletedProcess(argv, 0, "" if ignored else "a: test\nb: test\n")
        with guard:
            started.append(name)
            if name == sibling and runtime not in finished:
                raise AssertionError("同一库的两个集成目标并发占用工作目录")
            if len(started) - len(finished) > 2 or (name == last and not finished):
                raise AssertionError("第三库未等待空位")
        if other and name in (runtime, other):
            try:
                pair.wait()
            except threading.BrokenBarrierError as exc:
                raise AssertionError("两个独立库未能同时到达执行屏障") from exc
        if fault == "queued" and name == runtime:
            (build.source / last).write_bytes(b"swapped")
        if fault in ("queued", "early") and name == other and not release.wait(5):
            raise AssertionError("未收到换件或首个失败的证据")
        if name == runtime and last and not fault and not release.wait(5):
            raise AssertionError("另一库完成后未补位")
        if name == last:
            release.set()
        cases = sorted(selected[name]) if selected else ["a", "b"]
        flags = argv[argv.index("--color") + 2:]
        if flags != ["--test-threads=1", *(["--exact", *cases] if selected else [])]:
            raise AssertionError(f"执行范围或单线程参数错误 {flags}")
        cwd = argv[argv.index("--workdir") + 1] if build.container else str(kwargs["cwd"])
        package = name.partition(".")[0]
        if cwd != f"/source/crates/{package}":
            raise AssertionError("测试工作目录串库")
        mount = f"type=bind,src={build.source}/contracts/wasm,dst=/source/contracts/wasm,readonly"
        if (mount in argv) != (package == "onlyalpha-wasm-host"):
            raise AssertionError("WASM 输入未按库只读交付")
        with guard:
            if not build.container:
                tmp = Path(kwargs["env"]["TMPDIR"])
                if tmp.parent != build.batch or not tmp.is_dir() or tmp in temp_dirs:
                    raise AssertionError("原生 Linux 临时目录未隔离")
                temp_dirs.add(tmp)
            finished.append(name)
        count = len(cases)
        lines = [f"running {count} test{'s' if count != 1 else ''}", *(f"test {case} ... ok" for case in cases)]
        code = 0
        if fault == "exit":
            code = 71 if name == runtime else 72
        elif fault == "early" and name == runtime:
            code = 71
        elif fault == "exception":
            raise OSError(f"launch-{name}")
        elif fault == "unexpected" and name == other:
            raise RuntimeError("运行意外中断")
        elif fault == "unexpected":
            code = 71
        elif fault == "changed":
            executable.write_bytes(b"replacement")
        elif fault == "missing":
            lines.pop()
        elif fault == "duplicate":
            lines[-1] = lines[1]
        elif fault == "summary":
            count += 1
        lines.append(f"test result: ok. {count} passed; 0 failed; 0 ignored; 0 measured; "
                     f"{2-count} filtered out; finished in 0.01s")
        return subprocess.CompletedProcess(argv, code, "\n".join(lines) + "\n", f"diagnostic-{name}\n")

    def launch(argv, **kwargs):
        def wait():
            result = invoke(argv, **kwargs)
            logs[name][0].write(result.stdout.encode())
            return result.returncode

        executable = Path(argv[argv.index("--entrypoint") + 1] if build.container else argv[0])
        name = executable.name
        stdout, stderr = kwargs["stdout"], kwargs["stderr"]
        logs[name] = (stdout, stderr)
        stderr.write(f"diagnostic-{name}\n".encode())
        if fault == "invalid-stderr":
            stderr.write(b"\xff\n")
        if not Path(stderr.name).read_bytes().startswith(b"diagnostic-"):
            raise AssertionError("进程结束前未保留标准错误")
        return SimpleNamespace(wait=wait, args=argv)

    with (patch.object(subprocess, "run", invoke), patch.object(subprocess, "Popen", launch),
          redirect_stdout(out), redirect_stderr(err)):
        if fault == "ignored":
            reject("被忽略", backend.LinuxBuild.units, build, selected)
            if started or logs:
                raise ValueError("末库忽略必需项时提前执行")
            return
        try:
            status = backend.LinuxBuild.units(build, selected, functional=bool(sibling))
        except RuntimeError as exc:
            if fault != "unexpected" or str(exc) != "运行意外中断":
                raise
            status = 1
        else:
            if fault == "unexpected":
                raise ValueError("意外异常被吞掉")
    if sibling and "单元测试 0 项，功能测试 10 项" not in out.getvalue():
        raise ValueError("同包功能测试统计混淆或缺失")
    expected = {runtime, other} if fault and fault != "invalid-stderr" else planned
    if sorted(lists) != sorted((name, ignored) for name in planned for ignored in (False, True)):
        raise ValueError("完整与忽略发现必须每库各一次")
    if (runtime not in started[:2] or sorted(started) != sorted(expected) or sorted(finished) != sorted(expected)):
        raise ValueError(f"首批、停派或回收错误 {started} {finished}")
    if (bool(status) != (fault not in (None, "invalid-stderr")) or (fault == "exit" and status not in (71, 72))
            or (fault == "early" and status != 71)):
        raise ValueError(f"执行结果错误 {fault} {status} {err.getvalue()}")
    if fault == "queued" and (last in logs or last not in err.getvalue()):
        raise ValueError("排队期间替换的工件未在启动前拒绝")
    if fault == "exception":
        if any(err.getvalue().count(f"launch-{name}") != 1 for name in expected):
            raise ValueError("并发启动异常未全部报告")
        return
    reports = expected - {other} if fault == "unexpected" else expected
    if fault == "unexpected" and other not in err.getvalue():
        raise ValueError("意外异常未标识所属库")
    for name in reports:
        count = len(selected[name]) if selected else 2
        match = re.search(rf"Linux 库 {name} 发现 2 项，选择 {count} 项，起止 ([0-9.]+)\.\.([0-9.]+)，耗时 ([0-9.]+)s", out.getvalue())
        if not match:
            raise ValueError(f"逐库计数或计时缺失 {name}")
        start, end, elapsed = map(float, match.groups())
        if end < start or abs(end - start - elapsed) > 0.000002:
            raise ValueError("单调时钟与六位小数耗时不一致")
        if fault == "invalid-stderr" and (name not in logs or not Path(logs[name][1].name).read_bytes().endswith(b"\xff\n")):
            raise ValueError("标准错误的原始字节丢失")
        if (err.getvalue().count(f"[{name} stderr]\ndiagnostic-{name}\n") != 1
                or out.getvalue().count(f"[{name} stdout]\nrunning ") != 1):
            raise ValueError(f"未保留各库的两路原始输出 {fault} {name}")
    if fault == "exit" and not all(f"退出 {code}" in out.getvalue() for code in (71, 72)):
        raise ValueError("并发退出码未全部报告")
    if out.getvalue().count("test result:") != len(reports):
        raise ValueError("未保留原始汇总")
