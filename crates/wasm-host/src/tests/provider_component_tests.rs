use super::*;
use crate::{
    ResourceBudget, WasmHostEngine,
    provider::{ProviderComponent, World},
};
use std::sync::Arc;
use wit_component::{ComponentEncoder, StringEncoding, dummy_module, embed_component_metadata};
use wit_parser::ManglingAndAbi;

fn component(world: World) -> Vec<u8> {
    let (resolve, package) = provider_contract();
    let id = resolve.packages[*package].worlds[world.name()];
    let mut module = dummy_module(resolve, id, ManglingAndAbi::Standard32);
    embed_component_metadata(&mut module, resolve, id, StringEncoding::UTF8, true).unwrap();
    ComponentEncoder::default()
        .module(&module)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap()
}

#[test]
fn wit_compiled_source_and_broker_pass_exact_actual_type_checks() {
    let engine = Arc::new(WasmHostEngine::new().unwrap());
    for world in [World::Broker, World::DataSource] {
        let bytes = component(world);
        let digest = crate::sha256_hex(&bytes);
        let verified = ProviderComponent::compile(
            Arc::clone(&engine),
            world,
            &bytes,
            &digest,
            ResourceBudget::default(),
            16,
        )
        .unwrap();
        verified.instantiate().unwrap();
    }
}

#[test]
fn actual_component_for_another_world_is_rejected_before_start() {
    let engine = Arc::new(WasmHostEngine::new().unwrap());
    let bytes = component(World::DataSource);
    let digest = crate::sha256_hex(&bytes);
    let result = ProviderComponent::compile(
        engine,
        World::Broker,
        &bytes,
        &digest,
        ResourceBudget::default(),
        16,
    );
    assert!(matches!(result, Err(Error::ContractExportMismatch { .. })));
}
