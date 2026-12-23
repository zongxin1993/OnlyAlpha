from __future__ import annotations

import hashlib
import json
import sys
from collections import deque
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from .offline import reject
from support import _backend_checks as checks

from support._backend_checks import (
    ROOT, WATCH_SOURCE, check_verification_locks, source_files, time_left,
)


def check_readiness_requests():
    """只在临时目录验证登记。没有计划文件、实机授权、控制会话或容器。"""
    from .test_worker_compile_tree import CompileTreeProbe, prepare_tree_registration

    with TemporaryDirectory() as temp:
        base = Path(temp).resolve()
        root = base / "source"
        watch = root / WATCH_SOURCE
        compose = root / "deploy/docker-compose.verify.yml"
        for path, value in ((watch, b"watch"), (compose, b"compose")):
            path.parent.mkdir(parents=True)
            path.write_bytes(value)
            path.chmod(0o644)
        with (patch.object(checks, "ROOT", root), patch.object(Path, "cwd", return_value=root),
              patch.object(checks, "READINESS_ROOT", base / "memory"),
              patch.object(checks, "TREE_ROOT", base / "tree"),
              patch.object(checks, "TREE_RUN_ROOT", base / "observations"),
              patch.object(sys, "argv", ["scripts/issue_tests.py"])):
            source = checks.verification_source_sha256(root)
            files = checks.source_files(root)
            probe = checks.OfflineProbe(base, source, "graph")
            project = {"name": probe.name, "services": {"graph": probe.service}}
            with patch.object(probe, "run", return_value=json.dumps(project).encode()) as expand:
                reject("摘要", probe.check_assembly, {})
                probe.check_assembly(files)
                compose.write_bytes(b"changed")
                reject("摘要", probe.check_assembly, files)
                if expand.call_count != 1:
                    raise ValueError("冻结装配变更后仍尝试展开")
                compose.write_bytes(b"compose")
                compose.chmod(0o600)
                reject("权限", probe.check_assembly, files)
                compose.chmod(0o644)
                project["services"]["graph"] = dict(probe.service, read_only=False)
                expand.return_value = json.dumps(project).encode()
                reject("权限", probe.check_assembly, files)
            (base / "stop-watch").write_bytes(b"watch")
            (base / "request").write_bytes(b"fixture")
            tree = CompileTreeProbe(base / "tree_normal", source, "compile-tree", parent=base, scenario="tree_normal")
            with (patch.object(tree, "prepare", side_effect=ValueError("停止在准备阶段")) as prepare,
                  patch.object(tree, "failure")):
                reject("停止在准备阶段", tree.run_case, files, None)
                prepare.assert_called_once_with(files)
            for purpose, authorization, batch in (
                ("memory-readiness", "80fef5abaaff47a4a4a221d6dea81002", "a20ed45d902743f2985995708c548a79"),
                ("compile-tree", "ac5ee778fffa4aa79f8cabfc90445201", "6beda44ff053475f8ecbdc26beea184a"),
            ):
                args = ["python3", "scripts/issue_tests.py", "--area", "worker-local", "--group", purpose, "--linux"]
                binding = checks.readiness_binding(source, purpose)
                if (binding["argv"] != args or binding["purpose"] != purpose or binding["root"] != str(root)
                        or binding["source"] != source or binding["contract"] != "onlyalpha.worker-probe/2"
                        or binding["compose"] != hashlib.sha256(b"compose").hexdigest()
                        or binding["tools"]["/source/stop_watch.rs"] != hashlib.sha256(b"watch").hexdigest()
                        or {"plan", "checks"} & binding.keys()):
                    raise ValueError("专项登记未绑定实际用途、工具或输入")
                record = dict(binding, authorization=authorization, batch=batch, databases="d" * 64,
                              prior=sorted(checks.TREE_PENDING), pids=[3232])
                if purpose == "compile-tree":
                    record.update(session="01947e07-bb12-7a47-a6bd-7955e15d894c",
                                  authorization_text="离线合成用例，仅用于核验登记")
                    prepare_tree_registration(binding, record)
                    reject("授权原文", checks.readiness_request,
                           checks.tree_json(dict(record, authorization_text="批准计划")), source, purpose)
                    reject("会话", checks.readiness_request, checks.tree_json(dict(record, session="")), source, purpose)
                    reject("来源", checks.readiness_request,
                           checks.tree_json(dict(record, scenarios=record["scenarios"][::-1])), source, purpose)
                raw = (json.dumps(record, sort_keys=True, ensure_ascii=False) + "\n").encode()
                if checks.readiness_request(raw, source, purpose) != record:
                    raise ValueError("合法登记未原样读回")
                other = "compile-tree" if purpose == "memory-readiness" else "memory-readiness"
                reject("来源", checks.readiness_request, raw, source, other)
                missing = record.copy()
                del missing["authorization"]
                reject("来源", checks.readiness_request, checks.tree_json(missing), source, purpose)
                for change in (dict(plan="a" * 64, checks="b" * 64), dict(contract="onlyalpha.worker-probe/1"),
                               dict(source="0" * 64), dict(argv=args[:-1]), dict(image="other"), dict(tools={}),
                               dict(compose="1" * 64), dict(purpose="other"), dict(toolchain="other")):
                    reject("来源", checks.readiness_request, checks.tree_json(dict(record, **change)), source, purpose)
                reject("来源", checks.readiness_request, raw + b"\n", source, purpose)
                for spent in ("2f6cac72f66647078d60b341e7b6279b", "9f495a97f8654449b524802ff087b0bc"):
                    for key in ("authorization", "batch"):
                        reject("新批次", checks.readiness_request,
                               checks.tree_json(dict(record, **{key: spent})), source, purpose)
                reject("新批次", checks.readiness_request,
                       checks.tree_json(dict(record, batch=record["authorization"])), source, purpose)
                watch.write_bytes(b"changed")
                reject("来源", checks.readiness_request, raw, source, purpose)
                watch.write_bytes(b"watch")
                directory = checks.TREE_ROOT if purpose == "compile-tree" else checks.READINESS_ROOT
                directory.mkdir(mode=0o700)
                request = directory / "manual.request"
                request.write_bytes(raw)
                request.chmod(0o600)
                sys.argv[1:] = args[2:]
                evidence, digest, _ = checks.consume_readiness_request(purpose)
                if digest != source or checks.tree_original(evidence / "request", 16384)[0] != raw:
                    raise ValueError("消费时丢失原登记或来源绑定")
                try:
                    checks.consume_readiness_request(purpose)
                except FileExistsError:
                    pass
                else:
                    raise ValueError("同一登记被重复消费")
                if purpose == "compile-tree":
                    checks.tree_anchor(evidence, source)
                    external = checks.TREE_RUN_ROOT / "registration.json"
                    original = external.read_bytes()
                    external.rename(external.with_suffix(".missing"))
                    try:
                        checks.tree_anchor(evidence, source)
                    except FileNotFoundError:
                        pass
                    else:
                        raise ValueError("缺少独立登记仍能通过核验")
                    external.with_suffix(".missing").rename(external)
                    for change in (dict(session="01947e07-bb12-7a47-a6bd-7955e15d894d"),
                                   dict(binding_sha256="a" * 64), dict(request_sha256="0" * 64)):
                        external.write_bytes(checks.tree_json(dict(json.loads(original), **change)))
                        reject("外层登记", checks.tree_anchor, evidence, source)
                    external.write_bytes(original)
                    (evidence / "request").write_bytes(raw + b" ")
                    reject("消费原件", checks.tree_anchor, evidence, source)


def run_readiness(batch, files):
    with batch.attached_bootstrap():
        source_hash = files[WATCH_SOURCE][4:]
        checksum = ("exec", batch.cid, "/usr/bin/sha256sum", *batch.bootstrap_paths(source_hash))
        batch.reads = deque((*batch.memory_reads(), checksum, *batch.memory_reads()))
        batch.memory()
        batch.bootstrap_inputs(source_hash)
        if batch.reads or len(batch.monitor.cgroup) != 2:
            raise ValueError("内核双读或中间散列未完整执行")
    check_verification_locks()
    batch.check_budget(batch.monitor.original)
    if (batch.monitor.objects != {batch.cid} or len(batch.monitor.pairs) != 2 or batch.monitor.failed
            or batch.monitor.pressure.stopped or files != source_files(batch.source) or files != source_files(ROOT)):
        raise ValueError("就绪检查对象、来源或双库证据不完整")
    batch.check_readiness()
    first, last = batch.monitor.cgroup
    print("就绪检查内核采样（纳秒）", first, last, "间隔", last[0] - first[1],
          "双库检查", batch.monitor.pairs, flush=True)
    if batch.monitor.pressure.low:
        raise ValueError("末次 VM 低余量告警，暂不就绪")
    batch.monitor.report(batch.evidence)
    time_left(batch.deadline)
