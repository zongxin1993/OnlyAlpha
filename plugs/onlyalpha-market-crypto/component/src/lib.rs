//! Zero-import crypto market components built for their declared WIT world.
#[cfg(all(target_arch = "wasm32", not(feature = "historical-bars")))]
mod guest;

#[cfg(all(target_arch = "wasm32", feature = "historical-bars"))]
mod history;
