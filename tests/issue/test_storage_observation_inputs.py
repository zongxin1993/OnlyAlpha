from __future__ import annotations

import hashlib
import io
import json
from contextlib import redirect_stdout
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import Mock, patch
from uuid import UUID

from .offline import reject
from support import _backend_checks as backend
from support._backend_checks import (
    DATABASE_FIELDS, LAUNCH, MANUAL_FIXTURES, MIGRATION, OBSERVATION_DENIALS, PREFIX, STORAGE_FIELDS,
    BUSINESS_FIELDS, INGEST_FIELDS, SOURCE_EXECUTION, PUBLICATION_REPLY_LOSS, CHECK_EXTENSION, case_fields, case_inputs,
    HTTP_PUBLICATION, derived_run, verify_change, verify_source_executions, verify_source_start,
)
from support.libraries import checked_discovery


def check_http_receipts():
    facts = []
    history = {}
    # A 发布两份研究、下一开盘回测和两个市场各两次独立分钟回测，另有一份在途重启。B 发布一对，再取消一对。
    kinds = ("RESEARCH", "RESEARCH", "BACKTEST",
             "BACKTEST", "BACKTEST", "BACKTEST", "BACKTEST", "BACKTEST",
             "RESEARCH", "BACKTEST", "RESEARCH", "BACKTEST")
    for index, kind in enumerate(kinds, 1):
        command = str(UUID(int=index, version=4))
        run = derived_run(kind, command)
        facts.append(f"receipt {kind} {run} {command}")
        history[kind, run, command] = str(index)
    for n in (2, 4, 6, 8, 10):
        reject("预期工作集", verify_change, {}, dict(list(history.items())[:n]), facts[:n], HTTP_PUBLICATION)
    # 旧批次只为每个市场保留首个 Run，缺少两份复跑，不能抵扣本轮验收。
    keys = list(history)
    for missing in ((7,), (4, 6, 7), (4, 6)):
        prior = [i for i in range(len(facts)) if i not in missing]
        reject("预期工作集", verify_change, {}, {keys[i]: history[keys[i]] for i in prior},
               [facts[i] for i in prior], HTTP_PUBLICATION)
    reject("重复", verify_change, {}, history, facts[:-1] + [facts[1]], HTTP_PUBLICATION)
    reject("新增作业", verify_change, {}, {}, facts, HTTP_PUBLICATION)
    verify_change({}, history, facts, HTTP_PUBLICATION)


def check_storage_observation_inputs():
    check_http_receipts()
    check_source_delivery()
    config = {name: name for name in STORAGE_FIELDS}
    for name in OBSERVATION_DENIALS | {MIGRATION}:
        values = case_fields(config, name)
        expected = DATABASE_FIELDS | MANUAL_FIXTURES if name == MIGRATION else {
            "POSTGRES_DSN", "POSTGRES_READER_DSN", "POSTGRES_BUILDER_DSN",
            "POSTGRES_DATABASE", "POSTGRES_SEMANTIC_STORE_ID",
        }
        if values != {PREFIX + key: PREFIX + key for key in expected} or case_inputs(None, config, values, name, ()):
            raise ValueError("受理观察或迁移用例收到了其他用途的输入")
    if case_fields(config, SOURCE_EXECUTION).keys() != {PREFIX + k for k in BUSINESS_FIELDS | INGEST_FIELDS}:
        raise ValueError("来源执行的业务输入与应有权限不符")
    for name in (SOURCE_EXECUTION, PUBLICATION_REPLY_LOSS):
        if PREFIX + "BACKTEST_DAY_EVIDENCE_DIR" in case_fields(config, name):
            raise ValueError("业务进程不应获得整套外部行情输入目录")
    for name in (PUBLICATION_REPLY_LOSS, CHECK_EXTENSION):
        if PREFIX + "BACKTEST_PREPARATION_FIXTURE" in case_fields(config, name):
            raise ValueError("研究发布或扩展版本检查不应依赖回测来源选择")
    launch = case_fields(config, LAUNCH)
    if (PREFIX + "SOURCE_INSTALLATIONS" not in launch
            or any(PREFIX + key in launch for key in ("BACKTEST_PREPARATION_FIXTURE", "BINANCE_SPOT_EXCHANGE_INFO_PATH"))):
        raise ValueError("启动诊断须保留研究来源，且不得要求纯研究映像签发现货回测")
    listing = SOURCE_EXECUTION + ": test\n"
    reject("缺少", checked_discovery, MIGRATION + ": test\n", "", {SOURCE_EXECUTION})
    reject("忽略", checked_discovery, listing, listing, {SOURCE_EXECUTION})
    verify_source_start(0)
    verify_source_start(69_999_999_999)
    for elapsed_ns in (-1, 70_000_000_000, 70_000_000_001):
        reject("准备时间", verify_source_start, elapsed_ns)
    # 队列观察通过后，最后一轮工件校验和输入装配仍会耗时，超限时不能派发。
    progress = Mock(start=0)
    item = backend.Case("linux", "admission", SOURCE_EXECUTION)
    with (redirect_stdout(io.StringIO()),
          patch.object(backend.time, "monotonic_ns", return_value=70_000_000_000),
          patch.object(backend.subprocess, "Popen", side_effect=AssertionError("准备超时后仍派发"))):
        reject("准备时间", backend.exact, ["storage"], {}, {SOURCE_EXECUTION}, item, progress)
    check_source_receipts()


def check_source_delivery():
    from support._backend_checks import check_source_directory

    with TemporaryDirectory() as directory:
        root = Path(directory).resolve()
        plugin = root / "local.market_data"
        inputs = plugin / "input"
        inputs.mkdir(parents=True)
        digest = hashlib.sha256(b"original").hexdigest()
        (plugin / "installation.json").write_text(json.dumps({
            "type_id": plugin.name, "descriptor": {"artifacts": {"execution": digest}},
            "configurations": [{"objects": {"file": digest}}],
        }))
        (plugin / "component.wasm").write_bytes(b"original")
        original = inputs / "csv-file"
        original.write_bytes(b"original")
        check_source_directory(root)
        for extra in [root / ".env", plugin / "issuer.json", inputs / ".env", inputs / "unexpected"]:
            extra.write_bytes(b"undeclared")
            reject("来源", check_source_directory, root)
            extra.unlink()
        for link in (inputs / "link", plugin / "other"):
            link.symlink_to(original)
            reject("来源", check_source_directory, root)
            link.unlink()
        original.unlink()
        original.symlink_to(plugin / "component.wasm")
        reject("来源", check_source_directory, root)


def check_source_receipts():
    def uid(i):
        return str(UUID(int=i, version=4))

    day = "6a36fd3e81e9a308c126d9d19cc4736c1138c983b0a505e934648d44fbe6a565"
    records = []
    history = {}
    for i, name in enumerate(("query", "csv", "jsonl", "parquet", "recorded_a"), 1):
        command = uid(i)
        run = derived_run("BACKTEST", command)
        history["BACKTEST", run, command] = "0" * 64
        records.append(f"source {name} {uid(i+10)} {i:064x} {i+10:064x} {command} {run} "
                       f"{uid(i+20)} {i+20:064x} {day}")
    verify_source_executions({}, history, records)
    reject("缺失", verify_source_executions, {}, history, records[:-1])
    reject("历史", verify_source_executions, {}, {}, records)
    reject("错绑", verify_source_executions, {}, history,
           [records[0].replace(uid(21), uid(22)), *records[1:]])
    reject("错绑", verify_source_executions, {}, history,
           [records[0].replace(uid(1), uid(31)), *records[1:]])
    for wrong in (records[0].replace("query", "csv"),
                  records[0].replace(day, "01397416da266d9e2a4e6d118d8c2e59f91c8b9ea65a5a4877c0d1c93162baa3"),
                  records[0].replace(day, "8ae3d6f4dee7e5b167f8c446c1466609841bfd82c9d6b2cfa051a3aeeee5f997")):
        reject("来源", verify_source_executions, {}, history, [wrong, *records[1:]])
