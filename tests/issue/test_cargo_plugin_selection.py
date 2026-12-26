"""验证插件主包单测、功能测试、工件和外部专项的选择边界。"""

import json
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from support.libraries import TEST_PROFILE
from support.plugins import build_targets, plugin_targets, select_cases, select_targets
from .offline import archive_identity, archive_verifier, reject


def check_cargo_plugin_selection():
    with TemporaryDirectory() as directory:
        root = Path(directory).resolve()
        name = "onlyalpha-data-source-binance"
        base = root / "plugs" / name
        (base / "tests").mkdir(parents=True)
        manifest = base / "Cargo.toml"
        manifest.touch()
        source = base / "src/lib.rs"
        source.parent.mkdir()
        source.touch()
        # 库和集成目标允许同名，构建时须按目标类型区分。
        library = dict(kind=["lib"], name="quotes", src_path=str(source), test=True, crate_types=["lib"])
        targets = []
        for target in ("quotes", "wasm_artifacts", "public_contract", "backtest-input-evidence", "archive-replay"):
            path = base / "tests" / f"{target.replace('-', '_')}.rs"
            path.touch()
            targets.append(dict(kind=["test"], name=target, src_path=str(path), test=True, crate_types=["bin"]))
        package = dict(id=name, name=name, manifest_path=str(manifest), targets=[library, *targets])
        other = dict(package, id="other", name="other", manifest_path=str(root / "crates/other/Cargo.toml"))
        component = dict(package, id="nested", name="nested", manifest_path=str(base / "component/Cargo.toml"))
        metadata = dict(workspace_root=str(root), packages=[other, package, component],
                        workspace_members=[name, "other", "nested"])
        catalog = plugin_targets(metadata, root)
        expected = {"": library, **{target["name"]: target for target in targets}}
        if set(catalog) != {name} or catalog[name]["targets"] != expected:
            raise ValueError("插件发现范围错误")
        regular = select_targets(catalog, None, False)
        full = select_targets(plugin_targets(metadata, root, name), None, True)
        if regular != {name: {"", "quotes"}} or full != {name: {"", "quotes", "wasm_artifacts"}}:
            raise ValueError("插件验证遗漏单测、功能测试或混入专项")
        if (select_targets(catalog, None, True, lib_only=True) != {name: {""}}
                or select_targets(catalog, "quotes", True) != {name: {"quotes"}}):
            raise ValueError("插件单目标选择扩大")
        only_lib = dict(metadata, packages=[dict(package, targets=[library])], workspace_members=[name])
        if select_targets(plugin_targets(only_lib, root), None, False) != {name: {""}}:
            raise ValueError("没有功能测试的插件仍须运行单测")
        library["test"] = False
        reject("库目标", plugin_targets, metadata, root)
        library["test"] = True
        library["src_path"] = targets[2]["src_path"]
        reject("src/", plugin_targets, metadata, root)
        library["src_path"] = str(source)
        check_plugin_build(catalog[name], root / "quotes")
        check_archive_artifacts(root)
        reject("插件", plugin_targets, metadata, root, "other")
        reject("目标", select_targets, catalog, "unknown", True)
        reject("ONLYALPHA_WASM_CORE_DIR", select_targets, catalog, "wasm_artifacts", False)
        for target in ("public_contract", "backtest-input-evidence", "archive-replay"):
            reject("专项", select_targets, catalog, target, True)
        for target in targets[1:]:
            alias = dict(target, name="alias")
            package["targets"].append(alias)
            reject("绑定", plugin_targets, metadata, root)
            package["targets"].pop()
        targets[0]["src_path"] = str(manifest)
        reject("tests/", plugin_targets, metadata, root)

    normal = {
        "quotes": ({"a", "b", "shared"}, set()),
        "history": ({"a"}, set()),
        "": ({"shared", "module::unit"}, set()),
    }
    if select_cases(name, normal, "module::unit") != {"": {"module::unit"}}:
        raise ValueError("未选中插件源码单测")
    if select_cases(name, normal, "b") != {"quotes": {"b"}}:
        raise ValueError("插件单例选择扩大")
    reject("重复", select_cases, name, normal, "a")
    reject("重复", select_cases, name, normal, "shared")
    reject("不存在", select_cases, name, normal, "missing")
    reject("忽略", select_cases, name, {"quotes": ({"a", "b"}, {"b"})}, None)
    reject("忽略", select_cases, name, {"": ({"a", "b"}, {"b"})}, None)
    reject("为空", select_cases, name, {"quotes": (set(), set())}, None)
    broker = "onlyalpha-broker-binance"
    authorized = "spot_testnet::authorized_spot_testnet_limits_and_cancels"
    inventory = {"wasm_artifacts": ({"local", authorized}, {authorized})}
    if select_cases(broker, inventory, None) != {"wasm_artifacts": {"local"}}:
        raise ValueError("插件测试混入外部授权用例")
    reject("忽略", select_cases, broker, inventory, authorized)
    reject("忽略", select_cases, broker, {"wasm_artifacts": ({"local", authorized}, set())}, None)


def check_plugin_build(package, program):
    program.touch()
    lib_program = program.with_name("unit")
    lib_program.touch()
    target = package["targets"]["quotes"]
    artifact = dict(reason="compiler-artifact", package_id=package["id"], manifest_path=package["manifest_path"],
                    target=target, executable=str(program), profile=dict(test=True), fresh=True)
    unit = dict(artifact, target=package["targets"][""], executable=str(lib_program))

    def build(*records, keys=("quotes",)):
        stream = "".join(json.dumps(row) + "\n" for row in (*records, dict(reason="build-finished", success=True)))
        with patch("subprocess.check_output", return_value=stream) as cargo:
            result = build_targets(package, set(keys), {})
            command = cargo.call_args.args[0]
            features = [command[i + 1] for i, arg in enumerate(command) if arg == "--features"]
            expected = {("wasm_artifacts",): ["wasm-test"], ("archive-replay",): ["archive-replay-test"]}
            if features != expected.get(keys, []):
                raise ValueError("插件测试特性与选定的专项不符")
            if keys == ("archive-replay",) and command != [
                "cargo", "test", "--locked", "--offline", "-p", package["name"], "--no-run",
                "--message-format=json-render-diagnostics", "--features", "archive-replay-test",
                *TEST_PROFILE, "--test", "archive-replay",
            ]:
                raise ValueError("归档回放须离线单独构建指定测试目标")
            if ("--release" in command) != (keys == ("wasm_artifacts",)):
                raise ValueError("常规目标与 WASM 工件目标的构建方式不符")
            tests = [command[i + 1] for i, flag in enumerate(command) if flag == "--test"]
            if ("--lib" in command) != ("" in keys) or "--tests" in command or tests != [k for k in keys if k]:
                raise ValueError("构建范围超出选定的单测和功能测试目标")
            return result

    if build(artifact) != {"quotes": program}:
        raise ValueError("未选中插件自身的测试工件")
    if build(unit, artifact, keys=("", "quotes")) != {"": lib_program, "quotes": program}:
        raise ValueError("同名库和功能测试工件未分开")
    build(unit, keys=("",))
    build(dict(artifact, target=package["targets"]["wasm_artifacts"]), keys=("wasm_artifacts",))
    build(dict(artifact, target=package["targets"]["archive-replay"]), keys=("archive-replay",))
    reject("缺少", build, artifact, keys=("", "quotes"))
    reject("不符", build, dict(unit, target=dict(unit["target"], name="other")), keys=("",))
    reject("缺少", build)
    reject("重复", build, artifact, artifact)
    reject("包", build, dict(artifact, package_id="other"))
    reject("不符", build, dict(artifact, target=dict(target, kind=["lib"])))
    reject("不符", build, dict(artifact, target=dict(target, src_path=package["targets"]["public_contract"]["src_path"])))


def check_archive_artifacts(root):
    # 使用自定义 Cargo 输出目录。即使同名文件有相同内容，也不能改用别的构建。
    target = root / "custom-target"
    metadata = dict(target_directory=str(target))
    program = target / "debug/deps/archive_replay-0aef"
    program.parent.mkdir(parents=True)
    program.write_bytes(b"program")
    core = root / "onlyalpha_market_crypto_component.wasm"
    core.write_bytes(b"core")
    original = archive_identity(core)
    verify = archive_verifier(metadata, program, core, original)
    verify()
    for wrong in (root / "target/debug/deps" / program.name, target / "release/deps" / program.name,
                  target / "debug" / program.name, program.with_name("archive-replay-abc"),
                  program.with_name("archive_replay-xyz"), program.with_name("archive_replay-")):
        reject("路径", archive_verifier, metadata, wrong, core, original)
    reject("路径", archive_verifier, {}, program, core, original)
    reject("摘要", archive_identity, core, "0" * 64)
    for path in (core, program):
        verify = archive_verifier(metadata, program, core, archive_identity(core))
        replacement = root / "replacement"
        replacement.write_bytes(path.read_bytes())
        replacement.replace(path)
        reject("已被替换", verify)
        # 单独验证摘要比较，避免仅依赖文件系统的元数据变化。
        with patch("support._backend_checks.tool_identity", return_value=()):
            verify = archive_verifier(metadata, program, core, archive_identity(core))
            path.write_bytes(b"changed")
            reject("已被替换", verify)
