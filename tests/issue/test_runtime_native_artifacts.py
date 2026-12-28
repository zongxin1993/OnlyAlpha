from __future__ import annotations

from .offline import reject
from pathlib import Path
from support import _backend_checks as backend
from types import SimpleNamespace
from unittest.mock import patch
import hashlib
import json
import os
import tempfile

from support._backend_checks import (
    DEPLOYMENT_VIEW, ROOT, SPOT_HISTORY_SHA256, deployment_mounts, fixture_record,
    market_rule_inputs, native_build_inputs, native_handoff, paired_description,
    prepare_native_candidates, preserve_registry_times, reuse_cargo_source_times, runtime_mounts,
    source_files,
)


def check_source_freeze():
    """Git 清单独立于目录扫描。工作树的缓存和默认组权限不进入冻结副本。"""
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory).resolve() / "work"
        root.mkdir()
        code = root / "lib.rs"
        code.write_bytes(b"fn main() {}")
        code.chmod(0o664)
        (root / ".env").write_text("PRIVATE=host only\n")
        (root / ".env.example").write_text("# public template\n")
        (root / ".env.example").chmod(0o644)
        for cache in (".mypy_cache", ".ruff_cache", ".VSCodeCounter"):
            (root / cache).mkdir()
            (root / cache / "cache").write_bytes(b"host only")
        frozen = root.parent / "frozen"
        with (patch.object(backend, "ROOT", root),
              patch.object(backend, "inspect_output", return_value=b"lib.rs\0.env.example\0")):
            manifest = backend.freeze_linux_source(frozen)
            if (set(manifest) != {"lib.rs", ".env.example"} or source_files(frozen) != manifest
                    or (frozen / "lib.rs").stat().st_mode & 0o777 != 0o644
                    or code.stat().st_mode & 0o777 != 0o664):
                raise ValueError("冻结结果混入本机缓存或改动工作树权限")
            (frozen / "lib.rs").write_bytes(b"changed")
            if source_files(frozen) == manifest:
                raise ValueError("冻结副本篡改未被发现")
            for mode in (0o666, 0o755, 0o4644):
                code.chmod(mode)
                reject("未核实输入", backend.freeze_linux_source, root.parent / "bad")
            code.chmod(0o644)
            (root / "unlisted.rs").write_bytes(b"extra")
            reject("冻结来源", backend.freeze_linux_source, root.parent / "bad")
            (root / "link").symlink_to(code)
            reject("符号链接", backend.freeze_linux_source, root.parent / "bad")


def check_storage_scratch():
    def build():
        with backend.linux_build(storage=True):
            pass

    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory).resolve()
        output = root / "phase33-linux/out"
        output.parent.mkdir(mode=0o700)
        output.mkdir()
        with (patch.dict(os.environ, CARGO_TARGET_DIR=str(root)),
              patch.object(backend, "use_build_container", return_value=True),
              patch.object(backend, "LinuxBuild") as compiler):
            with patch.object(tempfile, "tempdir", str(output)):
                reject("可写输出", build)
            compiler.assert_not_called()
            with patch.object(tempfile, "tempdir", str(root)):
                build()
            scratch, actual = compiler.call_args.args
            if actual != output or scratch.parent != root or scratch.exists():
                raise ValueError("实库临时目录与持久输出未隔离或未回收")


def check_runtime_native_artifacts():
    check_source_freeze()
    check_storage_scratch()
    for arch, target, platform, machine in (("x86_64", "x86_64-unknown-linux-musl", "linux/amd64", 62),
                                            ("arm64", "aarch64-unknown-linux-musl", "linux/arm64", 183)):
        with patch.object(os, "uname", return_value=SimpleNamespace(machine=arch)):
            builder = backend.linux_builder()
            graph = backend.graph_command(None)
            command = backend.linux_container()
            if ((builder.target, builder.platform, builder.machine) != (target, platform, machine)
                    or graph[graph.index("--target") + 1] != target
                    or command[command.index("--platform") + 1] != platform):
                raise ValueError("目标、依赖图、镜像平台与 ELF 架构不一致")
    with patch.object(os, "uname", return_value=SimpleNamespace(machine="unknown")):
        reject("缺少对应架构", backend.linux_builder)
    fields = dict(repository="OnlyAlpha", source_revision="a" * 40, source_snapshot="b" * 64,
                  cargo_lock="c" * 64, toolchain="rustc-1.99.1-58cf8f9c3-musl")
    for purpose in (None, "launch", "completion"):
        bindings = fields
        prefix = "release"
        if purpose:
            scope = json.dumps({"purpose": purpose})
            bindings = dict(fields, diagnostic_scope=scope)
            prefix = f"diag-{purpose}-v1-{hashlib.sha256(scope.encode()).hexdigest()}"
        a, first = native_build_inputs(bindings, "A")
        b, second = native_build_inputs(bindings, "B")
        if (a == b or a.replace(b"post_link=none\n", b"post_link=strip--strip-all\n") != b
                or first["ONLYALPHA_NATIVE_BUILD_PROFILE"] != prefix + "-strip-none"
                or second["ONLYALPHA_NATIVE_BUILD_PROFILE"] != prefix + "-strip-symbols"
                or first["ONLYALPHA_NATIVE_BUILD_CLOSURE_SHA256"] != hashlib.sha256(a).hexdigest()
                or second["ONLYALPHA_NATIVE_BUILD_CLOSURE_SHA256"] != hashlib.sha256(b).hexdigest()):
            raise ValueError("两个槽位必须分别绑定自身后处理、配置及闭包")
    reject("拒绝诊断", prepare_native_candidates, ROOT, scope="unexpected")
    reject("配对身份", prepare_native_candidates, ROOT, purpose="launch")
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory).resolve()
        source = root / "batch/source"
        source.mkdir(parents=True)
        output = root / "out"
        output.mkdir()
        # 源码临时目录可能与构建卷不同，缓存更新不能借用该目录的同名文件。
        unrelated = source.parent / "cargo-source-times.json"
        unrelated.write_bytes(b"unrelated")

        def freeze_example(stamp, body):
            for name, content in (("lib.rs", body), ("other.rs", b"unchanged")):
                path = source / name
                path.write_bytes(content)
                os.utime(path, (stamp, stamp))
            manifest = source_files(source)
            reuse_cargo_source_times(source, manifest, output)
            if source_files(source) != manifest or unrelated.read_bytes() != b"unrelated":
                raise ValueError("复用编译输入时间改变了冻结内容")
            return tuple((source / name).stat().st_mtime for name in ("lib.rs", "other.rs"))

        if (freeze_example(100, b"a") != (100, 100) or freeze_example(200, b"a") != (100, 100)
                or freeze_example(300, b"b") != (300, 100) or freeze_example(400, b"a") != (400, 100)):
            raise ValueError("Cargo 未隔离未变、改动与回改的源码")
        lock = source / "Cargo.lock"
        registry = root / "registry"
        member = registry / "src/dependency/build.rs"
        member.parent.mkdir(parents=True)
        for stamp, content, expected in ((500, b"a", 500), (600, b"a", 500), (700, b"b", 700), (800, b"a", 800)):
            lock.write_bytes(content)
            os.utime(lock, (stamp, stamp))
            reuse_cargo_source_times(source, source_files(source), output)
            member.write_bytes(b"unchanged")
            preserve_registry_times(source, registry)
            if (member.stat().st_mtime != expected or member.parent.stat().st_mtime != expected
                    or member.read_bytes() != b"unchanged"):
                raise ValueError("依赖展开副本未跟随已核对的锁文件身份")
        view = root / "deployment"
        view.mkdir(mode=0o700)
        issuer = root / "issuer.json"
        fixture_record(issuer, {"offline": True})
        mounts = deployment_mounts(view, issuer)
        if ((view / "issuer.json").read_bytes() or mounts != [
                "--mount", f"type=bind,src={view},dst={DEPLOYMENT_VIEW},readonly",
                "--mount", f"type=bind,src={issuer},dst={DEPLOYMENT_VIEW}/issuer.json,readonly"]):
            raise ValueError("签发登录必须单独只读投递，挂载点不得含有登录内容")
        reject("组合", runtime_mounts, root, "C")
        reject("缺失", runtime_mounts, root, "A")
        fixture_record(root / f"{SPOT_HISTORY_SHA256}.wasm", {"wrong": True})
        reject("认证的内容", market_rule_inputs, root)
        (root / "spot-probe.wasm").write_bytes(b"unapproved")
        for slots in (("A",), ("B",), ("A", "B")):
            reject("摘要", runtime_mounts, root, *slots)
        canonical = b'{"schema_version":2}\n'
        if native_handoff(canonical) != {"schema_version": 2}:
            raise ValueError("规范交接无法读回")
        for malformed in (canonical[:-1], canonical + b"\n", b'{"schema_version":1,"schema_version":2}\n'):
            reject("规范", native_handoff, malformed)
        # 只替代离线子进程，真实文件的替换和跨配对隔离由当前入口判定。
        for slot in "AB":
            (root / f"OnlyAlpha-{slot}").write_bytes(slot.encode())
        build = SimpleNamespace(container=True)
        descriptions = {}
        with patch.object(backend, "describe_native", side_effect=["a", "b", "other"]) as probe:
            for slot, expected in (("A", "a"), ("B", "b"), ("A", "a"), ("B", "b")):
                if paired_description(build, root, slot, descriptions, "default") != expected:
                    raise ValueError("离线探针在两个槽位之间串用")
            if paired_description(build, root, "A", {}, "default") != "other" or probe.call_count != 3:
                raise ValueError("离线描述必须按配对和映像各执行一次")
            reject("构建绑定", paired_description, build, root, "A", descriptions, "launch")
            (root / "new").write_bytes(b"A")
            (root / "new").replace(root / "OnlyAlpha-A")
            reject("映像", paired_description, build, root, "A", descriptions, "default")
            (root / "spot-probe.wasm").write_bytes(b"changed")
            reject("探针", paired_description, build, root, "B", descriptions, "default")

        def replace_during_probe(*_):
            (root / "new").write_bytes(b"A")
            (root / "new").replace(root / "OnlyAlpha-A")
            return "stale"

        descriptions = {}
        with patch.object(backend, "describe_native", side_effect=replace_during_probe):
            reject("读取运行描述期间", paired_description, build, root, "A", descriptions, "default")
        with patch.object(backend, "describe_native", side_effect=ValueError("探针失败")):
            reject("探针失败", paired_description, build, root, "A", descriptions, "default")
        if descriptions:
            raise ValueError("换件或失败的探针不能留作后续复用")
