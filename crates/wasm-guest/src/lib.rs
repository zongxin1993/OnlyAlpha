//! Generated Rust bindings for OnlyAlpha WASM guests.

pub mod frozen;
#[cfg(target_arch = "wasm32")]
pub mod frozen_execution {
    wit_bindgen::generate!({ path: "../../contracts/wasm/v3", world: "frozen-source-v1", pub_export_macro: true });
}
#[cfg(target_arch = "wasm32")]
pub mod frozen_verification {
    wit_bindgen::generate!({ path: "../../contracts/wasm/v3", world: "frozen-source-verifier-v1", pub_export_macro: true });
}
#[cfg(target_arch = "wasm32")]
pub mod frozen_reference {
    wit_bindgen::generate!({ path: "../../contracts/wasm/v3", world: "frozen-reference-v1", pub_export_macro: true });
}
#[cfg(target_arch = "wasm32")]
pub mod frozen_reference_verification {
    wit_bindgen::generate!({ path: "../../contracts/wasm/v3", world: "frozen-reference-verifier-v1", pub_export_macro: true });
}
#[cfg(target_arch = "wasm32")]
pub mod market {
    wit_bindgen::generate!({
        path: "../../contracts/wasm/v3",
        world: "market-provider",
        pub_export_macro: true,
    });
}

#[cfg(target_arch = "wasm32")]
pub mod market_fees;

#[cfg(target_arch = "wasm32")]
pub mod source_lookup {
    wit_bindgen::generate!({
        path: "../../contracts/wasm/v3",
        world: "source-lookup-verifier",
        pub_export_macro: true,
    });
}

#[cfg(target_arch = "wasm32")]
pub mod source {
    wit_bindgen::generate!({
        path: "../../contracts/wasm/v3",
        world: "data-source-provider",
        pub_export_macro: true,
    });
}

#[cfg(target_arch = "wasm32")]
pub mod source_reference {
    wit_bindgen::generate!({
        path: "../../contracts/wasm/v3",
        world: "source-reference-verifier",
        pub_export_macro: true,
    });
}

#[cfg(target_arch = "wasm32")]
pub mod source_daily {
    wit_bindgen::generate!({
        path: "../../contracts/wasm/v3",
        world: "source-daily-verifier",
        pub_export_macro: true,
    });
}

#[cfg(target_arch = "wasm32")]
pub mod broker {
    wit_bindgen::generate!({
        path: "../../contracts/wasm/v3",
        world: "broker-provider",
        pub_export_macro: true,
    });
}

#[cfg(target_arch = "wasm32")]
pub mod broker_verifier {
    wit_bindgen::generate!({
        path: "../../contracts/wasm/v3",
        world: "broker-verifier",
        pub_export_macro: true,
    });
}

/// Preserve the complete nominal authority interface when encoding a Source component.
/// Invoke only in a data-source-provider core module.
#[cfg(target_arch = "wasm32")]
#[macro_export]
macro_rules! retain_source_authority_types {
    () => {
        const _: () = {
            use $crate::source::onlyalpha::provider::authority;
            #[used]
            static READ: fn(authority::BrokerRead) = drop;
            #[used]
            static SUBMIT: fn(authority::BrokerSubmit) = drop;
            #[used]
            static CANCEL: fn(authority::BrokerCancel) = drop;
            #[used]
            static RECONCILE: fn(authority::BrokerReconcile) = drop;
        };
    };
}

#[cfg(target_arch = "wasm32")]
pub mod market_history {
    wit_bindgen::generate!({
        path: "../../contracts/wasm/v3",
        world: "market-history-provider",
        pub_export_macro: true,
    });
}

#[cfg(test)]
#[path = "tests/frozen_window.rs"]
mod frozen_window;
