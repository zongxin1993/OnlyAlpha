from __future__ import annotations

from .offline import reject
from pathlib import Path

from support.libraries import (
    WASM_ENTRIES, check_component, library_batches, library_requirements, library_selection,
    trading_cases,
)


def check_cargo_library_selection():
    root = Path("/source")
    # 组件必须绑定已登记的包、路径和目标。组件不进入 crates 单测。
    component = "onlyalpha-broker-binance-component"
    directory = root / "plugs/onlyalpha-broker-binance/component"
    target = dict(kind=["cdylib", "rlib"], crate_types=["cdylib", "rlib"], test=True,
                  src_path=str(directory / "src/lib.rs"), name=component.replace("-", "_"))
    package = dict(name=component, targets=[target], manifest_path=str(directory / "Cargo.toml"))
    empty = set()
    sample = {"native::test"}
    runtime = "onlyalpha-runtime"
    quick = trading_cases("runtime")[runtime]
    long = trading_cases("runtime-long")[runtime]
    expected_long = {
        "trading::finite_owner::tests::finite_cash_cycles::callback_keeps_500_then_513_closed_cycles_in_one_session",
        "trading::finite_owner::tests::finite_cash_cycles::finite_cash_kernel_measures_1000_2000_4000_trades_in_one_session",
    }
    if (long != expected_long or quick & long or quick | long != trading_cases("all")[runtime]):
        raise ValueError("长期交易用例与日常选择重叠或缺失")
    roots = {runtime, "onlyalpha-wasm-host"}
    if (set(trading_cases("runtime")) != roots or library_batches(roots) != (roots,)
            or library_batches(roots | {"onlyalpha-order"}) != ({"onlyalpha-order"}, roots)
            or library_batches({runtime}) != ({runtime},)):
        raise ValueError("Runtime 快组和全库的构建根包不一致或单包选择扩大")
    kernel = {name: root / "crates" / name.removeprefix("onlyalpha-") for name in trading_cases("all")}
    required = library_requirements(kernel, root, empty, full=False)
    reject("缺少登记", library_requirements, kernel, root, required.keys() - {runtime}, full=True)
    if len(WASM_ENTRIES) != 14 or required.keys() & WASM_ENTRIES.keys():
        raise ValueError("组件登记或单测范围错误")
    check_component(package, root)
    reject("必需集合为空", library_selection, runtime, empty, empty, {})
    reject("缺少必需", library_selection, runtime, empty, empty, {runtime: sample})
    reject("被忽略", library_selection, runtime, sample, sample, {})
    reject("登记不符", check_component, dict(package, manifest_path="/other/Cargo.toml"), root)
    for change in (dict(name="unknown"), dict(kind=["lib"]), dict(crate_types=["lib"]),
                   dict(src_path="/other/src/lib.rs")):
        reject("登记不符", check_component, dict(package, targets=[dict(target, **change)]), root)
