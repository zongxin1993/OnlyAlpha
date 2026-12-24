from __future__ import annotations

import io
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import Mock, patch

from .offline import reject, run_backtest_example
from support import _backend_checks as checks

from support._backend_checks import (
    CARGO_REFERENCE, LINUX_CHECKS, check_cargo_case, linux_build_request,
    linux_worker_inputs,
)


def check_cargo_build_selection():
    from .offline import replay_artifacts, replay_cases

    replay = "archive_and_current_market_component_replay_through_the_cli"
    replay_cases({replay}, set())
    reject("缺少", replay_cases, {"other"}, set())
    reject("忽略", replay_cases, {replay}, {replay})
    package = Path("/source/examples/backtest")
    debug = Path("/out/debug")
    test = dict(package_id="example", manifest_path=str(package / "Cargo.toml"), profile=dict(test=True),
                target=dict(kind=["test"], name="wasm_replay", src_path=str(package / "tests/wasm_replay.rs")),
                executable=str(debug / "deps/wasm_replay-abcd"))
    binary = dict(test, profile=dict(test=False), executable=str(debug / "onlyalpha-backtest-example"),
                  target=dict(kind=["bin"], name="onlyalpha-backtest-example", src_path=str(package / "src/main.rs")))
    replay_artifacts([test, binary], package, debug)
    for records in ([test], [binary], [test, dict(binary, package_id="other")],
                    [test, dict(binary, executable="/tmp/other")], [test, binary, binary]):
        reject("回测示例", replay_artifacts, records, package, debug)
    with TemporaryDirectory() as empty, patch.dict(os.environ, {}, clear=True):
        # 即使环境变量为空，直接继承额外的文件描述符也必须在读取配置前拒绝。
        with open(os.devnull, "rb") as extra:
            os.set_inheritable(extra.fileno(), True)
            reject("额外继承描述符", run_backtest_example)
        reject("ONLYALPHA_BACKTEST_INPUT_DIR", run_backtest_example)
        os.environ.update(ONLYALPHA_BACKTEST_INPUT_DIR=empty, ONLYALPHA_WASM_CORE_DIR=empty,
                          ONLYALPHA_BACKTEST_RULES_SHA256="0" * 64, ONLYALPHA_BACKTEST_MARKET_SHA256="bad")
        reject("ONLYALPHA_BACKTEST_MARKET_SHA256", run_backtest_example)
        os.environ["ONLYALPHA_BACKTEST_MARKET_SHA256"] = "1" * 64
        reject("回测示例缺少", run_backtest_example)
        os.environ["ONLYALPHA_POSTGRES_DSN"] = "forbidden"
        reject("未登记输入", run_backtest_example)

    expected = {
        "build": ("cargo", "build", "--locked", "-p", "onlyalpha", "--bin", "OnlyAlpha"),
        "metadata": ("cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"),
        "example": ("cargo", "check", "--locked", "-p", "onlyalpha-backtest-example", "--bins"),
    }
    if set(LINUX_CHECKS) != set(expected) or any(linux_build_request(k) != v for k, v in expected.items()):
        raise ValueError("构建选择与实际用途不符")
    reject("例号", check_cargo_case, expected["build"], 7)
    reject("用途", check_cargo_case, expected["metadata"], 1)
    reject("用途", check_cargo_case, expected["example"], 2)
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
