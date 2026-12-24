from __future__ import annotations

import io
import os
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import patch

from .offline import reject
from support import _backend_checks as checks

from support._backend_checks import (
    DATABASE_FIELDS, LOCAL_PREFLIGHT_CASES, OBSERVER, PREFIX, RECHECK, REQUIRED_PREFLIGHT_CASES,
    STORAGE_FIELDS, case_fields, run_preflight,
)


def check_preflight_case_fields():
    ports = {"8123/tcp": [{"HostIp": "127.0.0.1", "HostPort": "28133"}]}
    exposed = {**ports, "9000/tcp": None, "9009/tcp": None}
    if checks.published_ports(exposed) != ports:
        raise ValueError("未发布的镜像端口不应算作宿主监听")
    for other in ([], [{"HostIp": "0.0.0.0", "HostPort": "9000"}], ports["8123/tcp"]):
        if checks.published_ports({**exposed, "9000/tcp": other}) == ports:
            raise ValueError("额外绑定或无法识别的端口不得忽略")
    check_host_preflight()
    local = {"preflight_rejects_missing_postgres_configuration",
             "preflight_rejects_non_test_database_configuration"}
    if LOCAL_PREFLIGHT_CASES != local or not local < REQUIRED_PREFLIGHT_CASES:
        raise ValueError("本机无库预检未严格限定为两个配置反例")
    with patch.dict(os.environ, {"DATABASE_URL": "unregistered"}, clear=True):
        reject("额外输入", checks.run_local_preflight)
    with (patch.dict(os.environ, {}, clear=True), patch.object(checks, "HostTarget") as target,
          patch.object(checks, "backend_output"), patch("builtins.print")):
        target.return_value.found = REQUIRED_PREFLIGHT_CASES
        target.return_value.run.return_value = 1
        if checks.run_local_preflight() != 1:
            raise ValueError("局部预检丢失原退出码")
        target.assert_called_once_with("preflight", REQUIRED_PREFLIGHT_CASES, local=True)
        target.return_value.run.assert_called_once_with({"RUST_TEST_THREADS": "1"}, selected=local)
    wrong = (REQUIRED_PREFLIGHT_CASES - local) | {"other", "unexpected"}
    for found in (local, wrong, REQUIRED_PREFLIGHT_CASES | {"extra"}):
        reject("用例名称", run_preflight, [], found, {}, None)
    reject("越权", run_preflight, [], REQUIRED_PREFLIGHT_CASES, {"ONLYALPHA_POSTGRES_DSN": "extra"}, None)
    config = {name: name for name in STORAGE_FIELDS}
    reject("独立签发", case_fields, config, RECHECK)
    observed = case_fields(config, OBSERVER)
    observation_fields = DATABASE_FIELDS | {"LINUX_RESEARCH_BIN_A", "STORAGE_TEST_RUNTIME_GENERATION"}
    if observed != {PREFIX + key: PREFIX + key for key in observation_fields}:
        raise ValueError("队列观察必须满足只读预检，禁止摄取、签发和可写文件根")


def check_host_preflight():
    """只给具名正例投递业务登录，不能混入完整预检或无库快测。"""
    from . import main

    case = "configured_isolated_databases_pass_backend_preflight"
    argv = ["issue_tests.py", "--preflight", "--case", case]
    dsn = "host=127.0.0.1 port=25433 dbname=sample_test user={} password=sample=1 sslmode=disable"
    fields = {
        "ONLYALPHA_POSTGRES_DSN": dsn.format("sample_node"),
        "ONLYALPHA_POSTGRES_BUILDER_DSN": dsn.format("sample_builder"),
        "ONLYALPHA_POSTGRES_READER_DSN": dsn.format("sample_reader"),
        "ONLYALPHA_POSTGRES_DATABASE": "sample_test",
        "ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID": "12345678-1234-4234-8234-123456789abc",
        "ONLYALPHA_CLICKHOUSE_URL": "http://127.0.0.1:28133",
        "ONLYALPHA_CLICKHOUSE_DATABASE": "sample_ch_test",
        "ONLYALPHA_CLICKHOUSE_USER": "sample_market",
        "ONLYALPHA_CLICKHOUSE_PASSWORD": "literal#= $HOME",
        "ONLYALPHA_CLICKHOUSE_ROLES": "",
        "ONLYALPHA_CLICKHOUSE_STORAGE_POLICY": "default",
        "ONLYALPHA_CLICKHOUSE_POLICY_READER_USER": "sample_policy",
        "ONLYALPHA_CLICKHOUSE_POLICY_READER_PASSWORD": "sample_policy_secret",
    }
    normal = "".join(f"{key}={value}\n" for key, value in fields.items())
    success = (f"running 1 test\ntest {case} ... ok\n\n"
               "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 18 filtered out; finished in 0.1s\n")
    with (TemporaryDirectory() as directory, patch.object(checks, "ROOT", Path(directory).resolve()),
          patch.dict(os.environ, {}, clear=True), patch("sys.argv", argv),
          patch("sys.stderr", new_callable=io.StringIO) as errors,
          patch("sys.stdout", new_callable=io.StringIO) as output,
          patch.object(checks, "database_endpoints", return_value=("pg", "ch")),
          patch.object(checks, "HostTarget") as target,
          patch.object(checks, "verify_host_endpoints") as endpoints,
          patch.object(subprocess, "run") as run):
        path = checks.ROOT / ".env"
        path.write_text("# 合成配置，禁止继承其他登录或展开变量\n\nPATH=/ignored\n"
                        "ONLYALPHA_CLICKHOUSE_INGEST_PASSWORD=not-for-preflight\n" + normal)
        path.chmod(0o600)
        target.return_value.found = REQUIRED_PREFLIGHT_CASES
        target.return_value.path = Path("/isolated/preflight")
        run.return_value = subprocess.CompletedProcess([], 0, success.encode(), b"")
        status = main()
        if status or "18 filtered out" not in output.getvalue() or not endpoints.called:
            raise ValueError("预检正例未核对端点或未单独计数")
        command, options = run.call_args.args[0], run.call_args.kwargs
        if (run.call_count != 1 or command[0] != "/isolated/preflight" or "--exact" not in command
                or command[command.index("--exact") + 1:] != [case]
                or options["env"] != {**fields, "RUST_TEST_THREADS": "1"}
                or options["stdin"] != subprocess.DEVNULL or options["input"] is not None):
            raise ValueError("本机正例漏传、越权或未按全名独立执行")
        with patch.dict(os.environ, {"ONLYALPHA_CLICKHOUSE_PASSWORD": "overridden", "ONLYALPHA_CLICKHOUSE_ROLES": ""}):
            if main() or run.call_args.kwargs["env"] != {
                **fields, "ONLYALPHA_CLICKHOUSE_PASSWORD": "overridden", "RUST_TEST_THREADS": "1"
            }:
                raise ValueError("进程环境未逐项覆盖文件")
            if set(checks.clean_environment()) & fields.keys():
                raise ValueError("登录泄漏到构建或发现环境")
        for key, value in (("ONLYALPHA_POSTGRES_DATABASE", "onlyalpha"),
                           ("ONLYALPHA_CLICKHOUSE_DATABASE", "onlyalpha"),
                           ("ONLYALPHA_CLICKHOUSE_PASSWORD", "")):
            run.reset_mock()
            with patch.dict(os.environ, {key: value}):
                if main() != 1 or run.called:
                    raise ValueError("测试误用普通库或以文件覆盖显式空值")
        path.unlink()
        with patch.dict(os.environ, fields):
            if main() or run.call_args.kwargs["env"] != {**fields, "RUST_TEST_THREADS": "1"}:
                raise ValueError("纯环境变量配置未生效")
        path.write_text(normal)
        path.chmod(0o600)
        with patch.dict(os.environ, {"ONLYALPHA_ENV_FILE": str(path)}):
            if main() or "ONLYALPHA_ENV_FILE" in run.call_args.kwargs["env"]:
                raise ValueError("显式配置路径未绑定或泄漏到用例")
        area = ["issue_tests.py", "--area", "storage-publication"]
        for bad in (argv + ["--linux"], argv[:-1] + ["preflight_rejects_wrong_postgres_store"],
                    argv[:2] + ["--group", "storage"], argv[:-1] + ["configured_isolated"],
                    area + ["--linux"], area + ["--case", case], area + ["--group", "control"]):
            with patch("sys.argv", bad):
                try:
                    main()
                except SystemExit as error:
                    if error.code == 2:
                        continue
                raise ValueError("本机预检误收其他选择，可能混入完整验收")
        run.return_value = subprocess.CompletedProcess([], 0, success.replace("18 filtered", "0 filtered").encode(), b"")
        if main() == 0:
            raise ValueError("预检正例接受了与发现清单不符的汇总")
        secret = fields["ONLYALPHA_CLICKHOUSE_PASSWORD"]
        run.return_value = subprocess.CompletedProcess([], 101, secret.encode(), secret.encode())
        if main() != 101 or secret in errors.getvalue() + output.getvalue():
            raise ValueError("预检失败未保留退出码或泄漏了驱动诊断")
        publication = "storage_publication_observes_missing_and_busy_original"
        reject("常规", checks.local_backend_selection, "storage", checks.storage_inventory(), publication)
        storage = SimpleNamespace(path=Path("/isolated/storage"), found={publication, "other"}, verify=lambda: None)
        read = checks.host_database_fields
        order = []

        def discover(name, _required):
            order.append(name)
            return storage if name == "storage" else target.return_value

        def read_after_discovery(file):
            order.append("read")
            return read(file)

        with (patch("sys.argv", area), patch.object(checks, "host_database_fields", read_after_discovery),
              patch.object(target, "side_effect", discover)):
            run.reset_mock()
            if main() != 101 or run.call_count != 1 or order != ["preflight", "storage", "read"]:
                raise ValueError("发布专项提前读取登录或预检失败后继续执行")
            run.reset_mock()
            completed = success.replace(case, publication).replace("18 filtered", "1 filtered")
            run.side_effect = [subprocess.CompletedProcess([], 0, text.encode(), b"") for text in (success, completed)]
            if main() != 0 or run.call_count != 2:
                raise ValueError("发布专项没有按顺序执行预检和查询")
            first, second = run.call_args_list
            expected = {k: v for k, v in fields.items() if k.startswith("ONLYALPHA_POSTGRES_")}
            if (first.args[0][-2:] != ["--exact", case] or first.kwargs["env"] != {**fields, "RUST_TEST_THREADS": "1"}
                    or second.args[0][0] != "/isolated/storage" or second.args[0][-2:] != ["--exact", publication]
                    or second.kwargs["env"] != {**expected, "RUST_TEST_THREADS": "1"}):
                raise ValueError("发布查询未精确选择或收到 PostgreSQL 以外的登录")
            run.side_effect = None
        run.reset_mock()
        for corrupt in (normal + "ONLYALPHA_CLICKHOUSE_ROLES=other\n", normal.replace("sample_builder", "sample_node"),
                        normal.replace("127.0.0.1", "192.0.2.1"), normal.replace("sample_ch_test", "production"),
                        normal.replace("sample_test", "production"), normal.replace("sample_market", "default"),
                        normal.replace("sample_policy_secret", ""), normal.replace("sample_policy", "sample_market"),
                        normal.replace("12345678-", "bad-"), normal.replace("ONLYALPHA_CLICKHOUSE_ROLES=\n", ""),
                        normal + "export OTHER=ignored\n", normal + "NUL=\x00\n"):
            path.write_text(corrupt)
            if main() != 1 or run.called:
                raise ValueError("本机预检未在交付凭据前拒绝非法配置")
        path.write_text(normal)
        path.chmod(0o644)
        if main() != 1 or run.called:
            raise ValueError("本机预检接受了其他用户可读的登录文件")
        original = path.rename(path.parent / "original")
        original.chmod(0o400)
        path.symlink_to(original)
        if main() != 1 or run.called:
            raise ValueError("本机预检接受了登录文件别名")
