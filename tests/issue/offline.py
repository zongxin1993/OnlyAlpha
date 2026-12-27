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


def archive_inputs(root, inputs):
    """按独立清单验证官方 ZIP 和校验原文，只展开指定的唯一 CSV。"""
    import hashlib
    import json
    import zipfile
    from pathlib import Path

    from support.libraries import target_digest

    data = root / "test-data"
    base = data / "crypto-backtest"
    spot = json.loads((data / "binance/public_archive_certification/source-manifest.json").read_bytes())
    month, = [entry for entry in spot["sources"] if entry["source_id"] == "BINANCE_SPOT_BTCUSDT_KLINE_1M_2024_01"]
    day = json.loads((base / "usdm-official-archive.json").read_bytes())
    for role in ("spot", "contract", "mark", "index"):
        source = base / "replay" / role
        if role == "spot":
            name = Path(month["url"]).name
            expected, content = month["archive_sha256"], month["content_sha256"]
            checksum = "58937db8d3f1d6aa0f5d8e7b8d091bb3db240b8198416f7527ba7590510bf760"
        else:
            name = Path(day[role]["uri"]).name
            expected, content = day[role]["zip_sha256"], day[role]["csv_sha256"]
            checksum = day[role]["checksum_sha256"]
        digest = source / "official-checksum.body"
        target_digest(digest, checksum)
        if digest.read_text("ascii").split() != [expected, name]:
            raise ValueError(f"{role} 官方校验文件与归档不符")
        path = source / "official-zip.body"
        target_digest(path, expected)
        member = Path(name).with_suffix(".csv").name
        with zipfile.ZipFile(path) as archive:
            if archive.namelist() != [member] or archive.getinfo(member).file_size > 8 << 20:
                raise ValueError(f"{role} 归档成员不符")
            raw = archive.read(member)
        if hashlib.sha256(raw).hexdigest() != content:
            raise ValueError(f"{role} 原始 CSV 摘要不符")
        (inputs / (member if role == "spot" else f"{role}.csv")).write_bytes(raw)


def archive_cases(found, ignored):
    from support.libraries import require_tests

    expected = {"spot_monthly_archive_and_market_component_replay", "usdm_recorded_tls_history_replay",
                "usdm_official_archive_replay", "weekly_momentum_author_loads_through_registry"}
    require_tests(found, ignored, expected)
    if found != expected:
        raise ValueError("归档回放存在未归类用例")
    return expected


def archive_identity(path, expected=None):
    from support._backend_checks import tool_identity
    from support.libraries import target_digest

    try:
        before = tool_identity(path.lstat())
        digest = target_digest(path, expected)
        if tool_identity(path.lstat()) != before:
            raise ValueError(f"归档回放工件在读取时已改变 {path.name}")
    except FileNotFoundError as error:
        raise ValueError(f"测试目标缺失 {path.name}") from error
    return before, digest


def archive_verifier(metadata, program, core, core_identity):
    import re
    from pathlib import Path

    target = metadata.get("target_directory")
    if (not isinstance(target, str) or not Path(target).is_absolute()
            or program.parent != Path(target) / "debug/deps"
            or not re.fullmatch("archive_replay-[0-9a-f]+", program.name)):
        raise ValueError("归档回放程序路径与当前 Cargo 构建不符")
    original = archive_identity(program)

    def verify():
        for path, identity in ((program, original), (core, core_identity)):
            if archive_identity(path) != identity:
                raise ValueError(f"归档回放工件已被替换 {path.name}")

    return verify


def run_archive_replay():
    import json
    import os
    import subprocess
    from pathlib import Path
    from tempfile import TemporaryDirectory

    from support.libraries import (
        ROOT, check_local_inputs, clean_environment, libtest_inventory, named_result, run_libtest,
    )
    from support.plugins import WASM_DIR, build_targets, plugin_targets

    check_local_inputs((WASM_DIR,), required=True)
    if not os.environ.get(WASM_DIR):
        raise ValueError(f"缺少 {WASM_DIR}")
    core = Path(os.environ[WASM_DIR]).resolve(strict=True) / "onlyalpha_market_crypto_component.wasm"
    core_identity = archive_identity(core, "acce054b1bb24e22a706a32d096570f341a4e8b0e4de0382239320660be5c18c")
    env = clean_environment()
    name, key = "onlyalpha-data-source-binance", "archive-replay"
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--offline", "--no-deps", "--format-version", "1"], cwd=ROOT, env=env,
    ))
    package = plugin_targets(metadata, ROOT, name)[name]
    cwd = Path(package["manifest_path"]).parent
    with TemporaryDirectory() as staging:
        archive_inputs(ROOT, Path(staging))
        path = build_targets(package, {key}, env)[key]
        verify = archive_verifier(metadata, path, core, core_identity)
        cases = archive_cases(*libtest_inventory(
            [str(path)], (), cwd=cwd, env=env, verify_target=verify,
        ))
        run_env = {**env, "ONLYALPHA_BACKTEST_INPUT_DIR": staging, WASM_DIR: str(core.parent)}
        verify()
        try:
            result = run_libtest([str(path)], ["--exact", *sorted(cases)], cwd, run_env, default_threads=1)
        finally:
            verify()
        print(result.stdout, end="", flush=True)
        return named_result(result.stdout, result.returncode, cases, cases)
