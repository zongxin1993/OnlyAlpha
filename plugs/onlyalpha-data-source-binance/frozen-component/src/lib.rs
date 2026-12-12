//! Frozen history component for the binance data source.
#[cfg(target_arch = "wasm32")]
onlyalpha_wasm_guest::export_frozen_component!(onlyalpha_data_source_binance::frozen::Reader);
