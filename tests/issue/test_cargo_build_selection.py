from __future__ import annotations

import io
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import Mock, patch

from .offline import archive_cases, archive_inputs, reject, run_archive_replay
from support import _backend_checks as checks

from support._backend_checks import (
    CARGO_REFERENCE, LINUX_CHECKS, check_cargo_case, linux_build_request,
    linux_worker_inputs,
)


def check_cargo_build_selection():
    cases = {"spot_monthly_archive_and_market_component_replay", "usdm_recorded_tls_history_replay",
             "usdm_official_archive_replay", "weekly_momentum_author_loads_through_registry"}
    archive_cases(cases, set())
    reject("缺少", archive_cases, cases - {"usdm_official_archive_replay"}, set())
    reject("忽略", archive_cases, cases, {"usdm_recorded_tls_history_replay"})
    reject("未归类", archive_cases, cases | {"extra"}, set())
    with TemporaryDirectory() as empty, patch.dict(os.environ, {}, clear=True):
        with open(os.devnull, "rb") as extra:
            os.set_inheritable(extra.fileno(), True)
            reject("额外继承描述符", run_archive_replay)
        reject("ONLYALPHA_WASM_CORE_DIR", run_archive_replay)
        stage = Path(empty).resolve()
        os.environ["ONLYALPHA_WASM_CORE_DIR"] = str(stage)
        reject("测试目标缺失", run_archive_replay)
        (stage / "onlyalpha_market_crypto_component.wasm").write_bytes(b"wrong")
        reject("摘要已改变", run_archive_replay)
        for key in ("ONLYALPHA_POSTGRES_DSN", "ONLYALPHA_BACKTEST_INPUT_DIR"):
            with patch.dict(os.environ, {key: "forbidden"}):
                reject("未登记输入", run_archive_replay)
        check_archive_rejection(stage)

    expected = {
        "build": ("cargo", "build", "--locked", "-p", "onlyalpha", "--bin", "OnlyAlpha"),
        "metadata": ("cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"),
        "bench": ("cargo", "check", "--locked", "-p", "onlyalpha-data-source-binance", "--bench", "spot_day"),
    }
    if set(LINUX_CHECKS) != set(expected) or any(linux_build_request(k) != v for k, v in expected.items()):
        raise ValueError("构建选择与实际用途不符")
    reject("例号", check_cargo_case, expected["build"], 7)
    reject("用途", check_cargo_case, expected["metadata"], 1)
    reject("用途", check_cargo_case, expected["bench"], 2)
    reject("用途", linux_build_request, "example")
    check_cargo_case(CARGO_REFERENCE, 7)
    reject("用途", linux_build_request, "unknown")
    reject("输入", linux_worker_inputs, {"unknown"})
    raw = b'{ "packages": [] }\n'
    build = SimpleNamespace(capture=Mock(return_value=raw), verify=Mock(), source=Path("/source"),
                            container=True, target=Path("/out"))
    with (io.TextIOWrapper(io.BytesIO(), encoding="utf-8", write_through=True) as output,
          patch.object(checks, "workspace_libraries") as validate,
          patch("sys.stdout", output), patch("sys.stderr", io.StringIO()) as diagnostics):
        # 第一次获取输出目录锁遇到竞争，等待提示不能混入元数据。
        with (TemporaryDirectory() as directory,
              patch("fcntl.flock", side_effect=[BlockingIOError, None]) as lock,
              checks.backend_output(Path(directory))):
            checks.LinuxBuild.libraries(build, report=True)
        build.capture.assert_called_once_with(expected["metadata"])
        validate.assert_called_once_with({"packages": []}, build.source, linux=True, linux_target="/out")
        build.verify.assert_called_once_with()
        if output.buffer.getvalue() != raw:
            raise ValueError("元数据输出未保留原文")
        if lock.call_count != 2 or not diagnostics.getvalue().strip():
            raise ValueError("未等待输出目录锁或缺少标准错误诊断")
        build.verify.side_effect = ValueError("源码变更")
        reject("源码变更", checks.LinuxBuild.libraries, build, report=True)
        build.verify.side_effect = None
        validate.side_effect = ValueError("元数据不符")
        reject("元数据不符", checks.LinuxBuild.libraries, build, report=True)
        if output.buffer.getvalue() != raw:
            raise ValueError("复核失败仍报告了元数据")


def check_archive_rejection(stage):
    import json
    import shutil

    data = Path("test-data")
    month = data / "binance/public_archive_certification/source-manifest.json"
    base = data / "crypto-backtest"
    spot = base / "replay/spot"
    for path in (month, base / "usdm-official-archive.json", spot / "official-zip.body",
                 spot / "official-checksum.body"):
        (stage / path).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(checks.ROOT / path, stage / path)
    # 保留官方归档，仅替换独立期望，必须在处理下一个市场前识别 CSV 不一致。
    manifest = json.loads((stage / month).read_bytes())
    source, = [row for row in manifest["sources"] if row["source_id"] == "BINANCE_SPOT_BTCUSDT_KLINE_1M_2024_01"]
    source["content_sha256"] = "0" * 64
    (stage / month).write_text(json.dumps(manifest))
    reject("原始 CSV 摘要不符", archive_inputs, stage, stage)
    for name in ("official-zip.body", "official-checksum.body"):
        (stage / spot / name).write_bytes(b"wrong")
        reject("摘要已改变", archive_inputs, stage, stage)
        shutil.copyfile(checks.ROOT / spot / name, stage / spot / name)
