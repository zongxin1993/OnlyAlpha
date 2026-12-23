"""按 Cargo 工作区和插件的 tests/ 目录发现、选择并核对测试。"""

import json
import os
import subprocess
from pathlib import Path

from .libraries import (
    ROOT, cargo_executables, clean_environment, libtest_inventory, named_result,
    run_libtest, target_digest,
)

WASM_DIR = "ONLYALPHA_WASM_CORE_DIR"
SPECIAL = {
    ("onlyalpha-data-source-binance", "backtest-input-evidence"): "回测输入综合专项",
    ("onlyalpha-data-source-binance", "public_contract"): "真实行情授权专项",
}
# 工件目标同时挂载真实服务用例。必须保持忽略，不能经单例筛选启用。
EXTERNAL = {
    ("onlyalpha-broker-binance", "wasm_artifacts"): {"spot_testnet::authorized_spot_testnet_limits_and_cancels"},
    ("onlyalpha-data-source-tushare", "wasm_artifacts"): {"wasm_daily::authorized_real_daily_archive_roundtrip"},
}


def plugin_targets(metadata, root, package_name=None):
    if Path(metadata["workspace_root"]) != root:
        raise ValueError("Cargo 工作区与当前仓库不符")
    catalog = {}
    for package in metadata["packages"]:
        manifest = Path(package["manifest_path"])
        base = manifest.parent
        if package["id"] not in metadata["workspace_members"] or base.parent != root / "plugs":
            continue
        name = package["name"]
        if name in catalog or manifest.resolve(strict=True) != base / "Cargo.toml":
            raise ValueError(f"插件清单重复或路径异常 {name}")
        targets = {}
        catalog[name] = {**package, "targets": targets}
        # Cargo 可为同一源码另取目标名。禁止通过别名或自动发现绕过专项边界。
        protected = {key for owner, key in SPECIAL if owner == name} | {"wasm_artifacts"}
        bindings = {base / "tests" / f"{key.replace('-', '_')}.rs": key for key in protected}
        for target in package["targets"]:
            if target["kind"] != ["test"] or not target["test"]:
                continue
            key = target["name"]
            path = Path(target["src_path"])
            if (key in targets or not path.is_file() or path.resolve() != path
                    or not path.is_relative_to(base / "tests")):
                raise ValueError(f"{name} 的目标 {key} 重复或不属于本插件 tests/")
            if (path in bindings or key in protected) and bindings.get(path) != key:
                raise ValueError(f"{name}/{key} 与专项源码绑定不符")
            targets[key] = target
    if package_name:
        if package_name not in catalog:
            raise ValueError(f"未知插件包 {package_name}")
        return {package_name: catalog[package_name]}
    if not catalog:
        raise ValueError("工作区无插件")
    return catalog


def target_requirement(name, key, wasm=False):
    if key == "wasm_artifacts" and not wasm:
        return f"需要 {WASM_DIR}"
    return SPECIAL.get((name, key))


def select_targets(catalog, test, wasm):
    selected = {}
    for name, package in sorted(catalog.items()):
        targets = package["targets"]
        if test and test not in targets:
            raise ValueError(f"{name} 缺少测试目标 {test}")
        keys = {test} if test else set(targets)
        runnable = {key for key in keys if not target_requirement(name, key, wasm)}
        if runnable:
            selected[name] = runnable
        elif len(catalog) == 1 and keys:
            reasons = [f"{key}（{target_requirement(name, key)}）" for key in sorted(keys)]
            raise ValueError(f"{name} 没有可运行的测试目标，{'、'.join(reasons)}")
    if not selected:
        raise ValueError("没有可运行的插件测试目标")
    return selected


def select_cases(name, inventories, case):
    selected = {}
    for key, (found, ignored) in inventories.items():
        if ignored != EXTERNAL.get((name, key), set()) or case in ignored:
            raise ValueError(f"{name}/{key} 忽略清单异常或选中了忽略用例")
        available = found - ignored
        if not available:
            raise ValueError(f"{name}/{key} 可执行用例为空")
        if case is None:
            selected[key] = available
        elif case in available:
            if selected:
                raise ValueError(f"用例名重复，请用 --test 指定目标 {case}")
            selected[key] = {case}
    if not selected:
        raise ValueError(f"所选目标中用例不存在 {case}")
    return selected


def build_targets(package, keys, env):
    name = package["name"]
    command = ["cargo", "test", "--locked", "--offline", "-p", name, "--no-run",
               "--message-format=json-render-diagnostics"]
    # 工件目标反复编译和装载真实 WASM，单独优化宿主，不改变其他目标的构建方式。
    if keys == {"wasm_artifacts"}:
        command.append("--release")
    for key in sorted(keys):
        command.extend(["--test", key])
    output = subprocess.check_output(command, cwd=ROOT, env=env, text=True)
    paths = {}
    for record in cargo_executables(output):
        actual = record["target"]
        key = actual.get("name")
        path = Path(record["executable"])
        if key not in keys or key in paths or path in paths.values():
            raise ValueError(f"{name} 返回额外或重复的测试目标 {key}")
        expected = package["targets"][key]
        if (record.get("package_id") != package["id"] or record.get("manifest_path") != package["manifest_path"]
                or record["profile"].get("test") is not True
                or any(actual.get(k) != expected[k] for k in ("kind", "crate_types", "src_path", "test"))):
            raise ValueError(f"{name}/{key} 的测试工件与工作区目标不符")
        paths[key] = path
    if keys != paths.keys():
        raise ValueError(f"{name} 缺少测试目标 {sorted(keys - paths.keys())}")
    return paths


def run_plugin_tests(args):
    env = clean_environment()
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--offline", "--no-deps", "--format-version", "1"], cwd=ROOT, env=env,
    ))
    catalog = plugin_targets(metadata, ROOT, args.package)
    if args.list:
        for name, package in sorted(catalog.items()):
            print(name)
            if not package["targets"]:
                print("  无 tests/ 目标")
            for key in sorted(package["targets"]):
                label = target_requirement(name, key) or "离线"
                print(f"  {key}（{label}）")
        return 0

    wasm = os.environ.get(WASM_DIR)
    selected = select_targets(catalog, args.test, bool(wasm))
    if any("wasm_artifacts" in keys for keys in selected.values()):
        if not Path(wasm).is_dir():
            raise ValueError(f"{WASM_DIR} 必须指向工件目录")
        wasm = str(Path(wasm).resolve(strict=True))
    if not args.test:
        for name, package in sorted(catalog.items()):
            for key in sorted(package["targets"].keys() - selected.get(name, set())):
                print(f"未选择 {name}/{key}（{target_requirement(name, key)}）", flush=True)
    total = count = 0
    for name, keys in selected.items():
        cwd = Path(catalog[name]["manifest_path"]).parent
        paths = {}
        for batch in (keys - {"wasm_artifacts"}, keys & {"wasm_artifacts"}):
            if batch:
                paths.update(build_targets(catalog[name], batch, env))
        if len(set(paths.values())) != len(paths):
            raise ValueError(f"{name} 的不同测试目标指向同一工件")
        digests = {key: target_digest(path) for key, path in paths.items()}
        inventories = {}
        for key, path in paths.items():
            inventories[key] = libtest_inventory(
                [str(path)], (), cwd=cwd, env=env, verify_target=lambda k=key: target_digest(paths[k], digests[k]),
            )
        for key, cases in sorted(select_cases(name, inventories, args.case).items()):
            run_env = {**env, WASM_DIR: wasm} if key == "wasm_artifacts" else env
            path = paths[key]
            print(f"运行 {name}/{key}，共 {len(cases)} 项", flush=True)
            target_digest(path, digests[key])
            result = run_libtest([str(path)], ["--exact", *sorted(cases)], cwd, run_env, default_threads=1)
            print(result.stdout, end="", flush=True)
            target_digest(path, digests[key])
            status = named_result(result.stdout, result.returncode, cases, inventories[key][0])
            if status:
                return status
            count += 1
            total += len(cases)
    print(f"插件测试通过，共 {len(selected)} 个插件，{count} 个目标，{total} 项")
    return 0
