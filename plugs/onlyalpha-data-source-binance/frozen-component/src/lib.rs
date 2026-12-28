//! Frozen history component for the binance data source.
#[cfg(all(target_arch = "wasm32", not(feature = "references")))]
onlyalpha_wasm_guest::export_frozen_component!(onlyalpha_data_source_binance::frozen::Reader);
#[cfg(all(target_arch = "wasm32", feature = "references"))]
onlyalpha_wasm_guest::export_frozen_reference!(
    onlyalpha_data_source_binance::frozen_reference::Reader
);
