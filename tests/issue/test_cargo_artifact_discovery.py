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
