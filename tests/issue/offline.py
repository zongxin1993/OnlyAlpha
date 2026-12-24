def reject(reason, fn, *args, **kw):
    try:
        fn(*args, **kw)
    except ValueError as error:
        if reason in str(error):
            return
        raise
    raise ValueError(f"离线反例意外放行 {reason}")


def run_offline() -> int:
    """合成边界回归。只用临时原件，不触碰现场登记、引擎、实测构建或控制会话。"""
    import sys
    from pathlib import Path

    if sys.version_info < (3, 11):
        raise ValueError("离线回归使用标准库 tomllib，请使用 Python 3.11 以上版本")

    from .test_development_handoff import check_development_handoff
    from .test_preparation_permissions import check_preparation_permissions
    from .test_cargo_build_selection import check_cargo_build_selection
    from .test_worker_probe_owner import check_worker_probe_owner
    from .test_preflight_pair_isolation import check_preflight_pair_isolation
    from .test_runtime_native_artifacts import check_runtime_native_artifacts
    from .test_preflight_case_fields import check_preflight_case_fields
    from .test_deployment_source_arguments import check_deployment_source_arguments
    from .test_storage_observation_inputs import check_storage_observation_inputs
    from .test_worker_group_selection import check_worker_group_selection
    from .test_worker_memory_readiness import check_readiness_requests
    from .test_cargo_artifact_discovery import check_cargo_artifact_discovery
    from .test_storage_takeover_selection import check_storage_takeover_selection
    from .test_cargo_library_selection import check_cargo_library_selection
    from .test_cargo_plugin_selection import check_cargo_plugin_selection
    from .test_cargo_deadline import check_cargo_deadline
    from .test_cargo_fault_trace import check_cargo_fault_trace

    groups = (
        check_development_handoff,
        check_preparation_permissions,
        check_cargo_build_selection,
        check_worker_probe_owner,
        check_preflight_pair_isolation,
        check_runtime_native_artifacts,
        check_preflight_case_fields,
        check_deployment_source_arguments,
        check_storage_observation_inputs,
        check_worker_group_selection,
        check_readiness_requests,
        check_cargo_artifact_discovery,
        check_storage_takeover_selection,
        check_cargo_library_selection,
        check_cargo_plugin_selection,
        check_cargo_deadline,
        check_cargo_fault_trace,
    )
    # 专项进程由各自的监督入口驱动，不能靠导入所有测试文件自动运行。
    dedicated = {"test_worker_schedule", "test_worker_stop_channel", "test_worker_compile_tree"}
    modules = {group.__module__.split(".")[-1] for group in groups}
    files = {path.stem for path in Path(__file__).parent.glob("test_*.py")}
    if modules | dedicated != files or len(modules) != len(groups) or modules & dedicated:
        raise ValueError(f"离线回归分组与用例文件不符 {sorted(files ^ (modules | dedicated))}")
    for group in groups:
        print(f"执行 {group.__name__}", flush=True)
        group()
    print(f"离线回归通过 {len(groups)} 组")
    return 0


def run_cache(targets) -> int:
    """复用具名测试的完整发现、忽略检查和逐例结果核对。"""
    from support import _backend_checks as backend
    from support.libraries import TEST_PROFILE, check_local_inputs, clean_environment, run_named_cargo_tests

    check_local_inputs(required=True)
    env = clean_environment()
    for (package, target), names in targets.items():
        flags = ["--test", target] if target else ["--lib"]
        command = ["cargo", "test", "--locked", "--offline", "-p", package, *flags, *TEST_PROFILE]
        print("缓存回归", package, *flags, f"{len(names)} 项", flush=True)
        if package == "onlyalpha":
            if target:
                raise ValueError("缓存专项仅允许根包库单测")
            status = backend.run_backend_tests("lib", None, lib_cases=names)
        else:
            status = run_named_cargo_tests(command, names, "--exact", *sorted(names), env=env)
        if status:
            return status
    print("缓存与状态回归通过", sum(map(len, targets.values())), "项")
    return 0


def replay_artifacts(records, package, debug):
    import re
    from pathlib import Path

    name = "onlyalpha-backtest-example"
    tests = [r for r in records if r["target"]["kind"] == ["test"]]
    bins = [r for r in records if r["target"]["kind"] == ["bin"] and r["target"].get("name") == name]
    if len(tests) != 1 or len(bins) != 1:
        raise ValueError("回测示例测试目标或程序不唯一")
    test, binary = tests[0], bins[0]
    program = Path(test["executable"])
    if (not test.get("package_id") or binary.get("package_id") != test["package_id"]
            or any(r.get("manifest_path") != str(package / "Cargo.toml") for r in (test, binary))
            or test["profile"].get("test") is not True or binary["profile"].get("test") is not False
            or test["target"].get("name") != "wasm_replay"
            or test["target"].get("src_path") != str(package / "tests/wasm_replay.rs")
            or program.parent != debug / "deps" or not re.fullmatch("wasm_replay-[a-f0-9]+", program.name)
            or binary["target"].get("src_path") != str(package / "src/main.rs")
            or binary["executable"] != str(debug / name)):
        raise ValueError("回测示例的测试程序与被测 CLI 不属于同一构建")
    return program, debug / name


def replay_cases(found, ignored):
    from support.libraries import require_tests

    expected = {"archive_and_current_market_component_replay_through_the_cli"}
    require_tests(found, ignored, expected)
    if found != expected:
        raise ValueError("回测示例存在未归类用例")
    return expected


def run_backtest_example() -> int:
    """隔离构建和发现，只向实际回放交付原件副本、工件目录和独立摘要。"""
    import os
    import re
    import shutil
    import subprocess
    from pathlib import Path
    from tempfile import TemporaryDirectory

    from support.libraries import (
        ROOT, TEST_PROFILE, cargo_executables, check_local_inputs, clean_environment,
        libtest_inventory, named_result, run_libtest, target_digest,
    )

    source = "ONLYALPHA_BACKTEST_INPUT_DIR"
    wasm = "ONLYALPHA_WASM_CORE_DIR"
    digests = ("ONLYALPHA_BACKTEST_RULES_SHA256", "ONLYALPHA_BACKTEST_MARKET_SHA256")
    check_local_inputs((source, wasm, *digests), required=True)
    for key in (source, wasm, *digests):
        if not os.environ.get(key):
            raise ValueError(f"回测示例缺少 {key}")
    for key in digests:
        if not re.fullmatch("[0-9a-f]{64}", os.environ[key]):
            raise ValueError(f"{key} 需要小写 SHA-256 摘要")
    inputs = Path(os.environ[source])
    core = Path(os.environ[wasm]).resolve()
    originals = ("BTCUSDT-1m-2024-01.csv", "exchangeInfo.json", "exchangeInfo.at")
    for path in [*(inputs / name for name in originals), core / "onlyalpha_market_crypto_component.wasm"]:
        if not path.is_file():
            raise ValueError(f"回测示例缺少 {path.name}")

    env = clean_environment()
    package = ROOT / "examples/backtest"
    command = ["cargo", "test", "--locked", "--offline", "-p", "onlyalpha-backtest-example",
               "--test", "wasm_replay", "--features", "wasm-test", *TEST_PROFILE,
               "--no-run", "--message-format=json-render-diagnostics"]
    records = cargo_executables(subprocess.check_output(command, cwd=ROOT, env=env, text=True))
    debug = ROOT / env.get("CARGO_TARGET_DIR", "target") / "debug"
    program, binary = replay_artifacts(records, package, debug)

    def identity(path):
        info = path.stat()
        return info.st_dev, info.st_ino, info.st_ctime_ns, target_digest(path)

    original = identity(program), identity(binary)

    def verify():
        if original != (identity(program), identity(binary)):
            raise ValueError("回测示例或被测程序已被替换")

    cases = replay_cases(*libtest_inventory([str(program)], (), env=env, cwd=package, verify_target=verify))
    with TemporaryDirectory() as staging:
        # Rust 用例会在输入目录内生成组件，始终使用副本以免改动原件目录。
        for name in originals:
            shutil.copyfile(inputs / name, Path(staging) / name)
        run_env = {**env, source: staging, wasm: str(core), **{k: os.environ[k] for k in digests}}
        verify()
        result = run_libtest([str(program)], ["--exact", *sorted(cases)], package, run_env, default_threads=1)
        print(result.stdout, end="", flush=True)
        verify()
        return named_result(result.stdout, result.returncode, cases, cases)
