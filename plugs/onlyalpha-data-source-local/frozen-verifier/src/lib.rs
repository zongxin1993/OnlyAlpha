//! Frozen history verifier for the local data source.
#[cfg(target_arch = "wasm32")]
onlyalpha_wasm_guest::export_frozen_verifier!(onlyalpha_data_source_local::frozen::Reader);
