from __future__ import annotations

from .offline import reject
from pathlib import Path
from tempfile import TemporaryDirectory
import json

from support._backend_checks import (
    CONTROL_CASES, WORKER_STORAGE_CASES, backend_artifacts, executable_identity,
)
from support.libraries import (
    cargo_executables, checked_discovery, named_result,
)


def check_cargo_artifact_discovery():
    from support import _backend_checks as checks

    # 普通 Cargo 构建不启动实库目标。两个受控入口都必须能显式构建完整目标。
    for name in ("cli", "lib", "bin", "preflight", "storage"):
        args = checks.build_settings(name, local=True)[0]
        expected = ["backend-test"] if name in ("preflight", "storage") else []
        if [args[i + 1] for i, flag in enumerate(args) if flag == "--features"] != expected:
            raise ValueError(f"{name} 的专项特性选择错误")
    paired = checks.test_command("storage", "preflight")
    if paired.count("backend-test") != 1:
        raise ValueError("配对专项未启用 Backend 集成目标")

    # 只有受控签发子进程可以忽略。登记以外、漏挂、误忽略、漏标忽略都必须拒绝。
    helpers = {checks.ROLE_INPUTS, checks.ISSUER_SNAPSHOTS, checks.COMMIT_RELAY}
    known = checks.storage_inventory()
    if not {"control::memory_stop_prevents_restart", *helpers, *CONTROL_CASES} <= known:
        raise ValueError("正式 Storage 清单遗漏停验、签发或控制用例")
    checks.verify_storage_inventory(known, helpers, complete=True)
    for found, ignored in (
        (known | {"unclassified"}, helpers),
        (known - {checks.LEASE_DEADLINE}, helpers),
        (known, helpers | CONTROL_CASES),
        (known, helpers - {checks.ROLE_INPUTS}),
    ):
        reject("Storage", checks.verify_storage_inventory, found, ignored, complete=True)
    ordinary = checks.local_storage_cases()
    if not CONTROL_CASES <= ordinary or ordinary - known or ordinary & (
        helpers | checks.REQUIRED_STORAGE_ADMISSION_CASES | checks.TAKEOVER_DISCOVERY
        | {"control::memory_stop_prevents_restart", checks.PROBE, checks.SERIES}
    ):
        raise ValueError("常规功能测试遗漏控制用例或引入受控专项")
    reject("常规", checks.local_backend_selection, "storage", known, checks.PROBE)
    reject("常规", checks.local_backend_selection, "preflight", checks.REQUIRED_PREFLIGHT_CASES,
           "configured_isolated_databases_pass_backend_preflight")
    if checks.local_backend_selection("lib", {"a", "b"}, "a") != {"a"}:
        raise ValueError("根包单测未按全名选择")
    for kind in ("lib", "bin"):
        reject("为空", checks.local_backend_selection, kind, set(), None)
    targets = [dict(kind=[kind], name=name, test=True, src_path=str(checks.ROOT / src))
               for kind, name, src in (("lib", "onlyalpha", "src/lib.rs"), ("bin", "OnlyAlpha", "src/main.rs"))]
    targets.extend(dict(kind=["test"], name=name, test=True, src_path=str(checks.ROOT / "tests/support" / name / "main.rs"))
                   for name in ("cli", "preflight", "storage", "api"))
    package = dict(name="onlyalpha", id="root", manifest_path=str(checks.ROOT / "Cargo.toml"))
    for items in (targets, targets[:-1], targets[:-2] + targets[-1:], targets + [dict(targets[-1], name="unassigned")]):
        metadata = dict(packages=[dict(package, targets=items)], workspace_members=["root"])
        if items is targets:
            checks.verify_backend_targets(metadata)
        else:
            reject("未归类", checks.verify_backend_targets, metadata)

    with TemporaryDirectory() as directory:
        debug = Path(directory).resolve() / "debug"
        deps = debug / "deps"
        deps.mkdir(parents=True)
        program = debug / "OnlyAlpha"
        program.write_bytes(b"executable")
        program.chmod(0o700)
        original = executable_identity(program)
        linked = deps / "OnlyAlpha-abcd"
        linked.hardlink_to(program)
        if executable_identity(program)[-1] != original[-1]:
            raise ValueError("同一构建的发布路径与原工件内容不符")
        reject("链接", executable_identity, linked)
        extra = debug / "unregistered"
        extra.hardlink_to(program)
        reject("链接", executable_identity, program)
        linked.unlink()
        linked.symlink_to(extra)
        reject("链接", executable_identity, program)
    root, out = Path("/source"), Path("/out")
    test = dict(reason="compiler-artifact", manifest_path="/source/Cargo.toml", package_id="onlyalpha",
                target=dict(kind=["test"], name="storage", src_path="/source/tests/support/storage/main.rs"),
                profile=dict(test=True), fresh=False, executable="/out/debug/deps/storage-abcd")
    binary = dict(test, target=dict(kind=["bin"], name="OnlyAlpha", src_path="/source/src/main.rs"),
                  profile=dict(test=False), executable="/out/debug/OnlyAlpha")
    stream = "".join(json.dumps(r) + "\n" for r in (test, binary, dict(reason="build-finished", success=True)))
    if backend_artifacts(cargo_executables(stream), "storage", root, out) != (
            Path(test["executable"]), False, Path(binary["executable"])):
        raise ValueError("同次测试工件选择错误")
    for records in ([binary], [test, test, binary], [test, dict(test, executable="/out/storage"), binary]):
        reject("不唯一", backend_artifacts, records, "storage", root, out)
    reject("目标不符", backend_artifacts, [dict(test, executable="/out/storage"), binary], "storage", root, out)
    for records in ([test], [test, binary, binary], [test, dict(binary, package_id="other")],
                    [test, dict(binary, executable="/other/debug/OnlyAlpha")]):
        reject("实际 Backend", backend_artifacts, records, "storage", root, out)
    listing = "".join(name + ": test\n" for name in sorted(WORKER_STORAGE_CASES))
    first, _, rest = listing.partition("\n")
    reject("缺少", checked_discovery, rest, "", WORKER_STORAGE_CASES)
    reject("重名", checked_discovery, listing + listing, "", WORKER_STORAGE_CASES)
    reject("忽略", checked_discovery, listing, first + "\n", WORKER_STORAGE_CASES)
    if (named_result("", 101, CONTROL_CASES, WORKER_STORAGE_CASES) != 101
            or not named_result("", 0, CONTROL_CASES, WORKER_STORAGE_CASES)):
        raise ValueError("丢失原失败码或接受了零执行")
