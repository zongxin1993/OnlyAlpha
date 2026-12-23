"""验证插件入口只选择所属插件 tests/ 中可离线运行的 Cargo 目标。"""

import json
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from support.plugins import build_targets, plugin_targets, select_cases, select_targets
from .offline import reject


def check_cargo_plugin_selection():
    with TemporaryDirectory() as directory:
        root = Path(directory).resolve()
        name = "onlyalpha-data-source-binance"
        base = root / "plugs" / name
        (base / "tests").mkdir(parents=True)
        manifest = base / "Cargo.toml"
        manifest.touch()
        targets = []
        for target in ("quotes", "wasm_artifacts", "public_contract", "backtest-input-evidence"):
            path = base / "tests" / f"{target.replace('-', '_')}.rs"
            path.touch()
            targets.append(dict(kind=["test"], name=target, src_path=str(path), test=True, crate_types=["bin"]))
        package = dict(id=name, name=name, manifest_path=str(manifest), targets=targets + [dict(kind=["lib"])])
        other = dict(package, id="other", name="other", manifest_path=str(root / "crates/other/Cargo.toml"))
        component = dict(package, id="nested", name="nested", manifest_path=str(base / "component/Cargo.toml"))
        metadata = dict(workspace_root=str(root), packages=[other, package, component],
                        workspace_members=[name, "other", "nested"])
        catalog = plugin_targets(metadata, root)
        if set(catalog) != {name} or set(catalog[name]["targets"]) != {t["name"] for t in targets}:
            raise ValueError("插件发现范围错误")
        regular = select_targets(catalog, None, False)
        full = select_targets(plugin_targets(metadata, root, name), None, True)
        if regular != {name: {"quotes"}} or full != {name: {"quotes", "wasm_artifacts"}}:
            raise ValueError("普通插件验证混入专项或遗漏工件测试")
        check_plugin_build(catalog[name], root / "quotes")
        reject("插件", plugin_targets, metadata, root, "other")
        reject("目标", select_targets, catalog, "unknown", True)
        reject("ONLYALPHA_WASM_CORE_DIR", select_targets, catalog, "wasm_artifacts", False)
        for target in ("public_contract", "backtest-input-evidence"):
            reject("专项", select_targets, catalog, target, True)
        for target in targets[1:]:
            alias = dict(target, name="alias")
            package["targets"].append(alias)
            reject("绑定", plugin_targets, metadata, root)
            package["targets"].pop()
        targets[0]["src_path"] = str(manifest)
        reject("tests/", plugin_targets, metadata, root)

    normal = {"quotes": ({"a", "b"}, set()), "history": ({"a"}, set())}
    if select_cases(name, normal, "b") != {"quotes": {"b"}}:
        raise ValueError("插件单例选择扩大")
    reject("重复", select_cases, name, normal, "a")
    reject("不存在", select_cases, name, normal, "missing")
    reject("忽略", select_cases, name, {"quotes": ({"a", "b"}, {"b"})}, None)
    reject("为空", select_cases, name, {"quotes": (set(), set())}, None)
    broker = "onlyalpha-broker-binance"
    authorized = "spot_testnet::authorized_spot_testnet_limits_and_cancels"
    inventory = {"wasm_artifacts": ({"local", authorized}, {authorized})}
    if select_cases(broker, inventory, None) != {"wasm_artifacts": {"local"}}:
        raise ValueError("插件测试混入外部授权用例")
    reject("忽略", select_cases, broker, inventory, authorized)
    reject("忽略", select_cases, broker, {"wasm_artifacts": ({"local", authorized}, set())}, None)


def check_plugin_build(package, program):
    target = package["targets"]["quotes"]
    artifact = dict(reason="compiler-artifact", package_id=package["id"], manifest_path=package["manifest_path"],
                    target=target, executable=str(program), profile=dict(test=True), fresh=True)

    def build(*records, key="quotes"):
        stream = "".join(json.dumps(row) + "\n" for row in (*records, dict(reason="build-finished", success=True)))
        with patch("subprocess.check_output", return_value=stream) as cargo:
            result = build_targets(package, {key}, {})
            command = cargo.call_args.args[0]
            if ("--release" in command) != (key == "wasm_artifacts"):
                raise ValueError("常规目标与 WASM 工件目标的构建方式不符")
            return result

    if build(artifact) != {"quotes": program}:
        raise ValueError("未选中插件自身的测试工件")
    build(dict(artifact, target=package["targets"]["wasm_artifacts"]), key="wasm_artifacts")
    reject("缺少", build)
    reject("重复", build, artifact, artifact)
    reject("不符", build, dict(artifact, package_id="other"))
    reject("不符", build, dict(artifact, target=dict(target, kind=["lib"])))
    reject("不符", build, dict(artifact, target=dict(target, src_path=package["targets"]["public_contract"]["src_path"])))
