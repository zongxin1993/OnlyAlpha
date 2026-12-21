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

#[test]
fn frozen_market_rechecks_bytes_world_and_limits_on_every_open() {
    let budget = ResourceBudget::default();
    for world in [World::Market, World::MarketHistory] {
        let bytes = component(world);
        let digest = crate::sha256_hex(&bytes);
        let open = |world, bytes: &[u8], budget, handles| {
            ProviderComponent::frozen_market(world, bytes, &digest, budget, handles)
        };
        let original = open(world, &bytes, budget, 16).unwrap();
        let first = original.instantiate().unwrap();
        let second = open(world, &bytes, budget, 8)
            .unwrap()
            .instantiate()
            .unwrap();
        drop(first);
        drop(second);
        let mut changed = bytes.clone();
        changed[0] ^= 1;
        assert!(matches!(
            open(world, &changed, budget, 16),
            Err(Error::Sha256Mismatch { .. })
        ));
        let mut reduced = budget;
        reduced.max_artifact_bytes = bytes.len() - 1;
        assert!(matches!(
            open(world, &bytes, reduced, 16),
            Err(Error::InvalidArtifact(_))
        ));
        assert!(matches!(
            open(world, &bytes, budget, 2),
            Err(Error::InvalidBudget(_))
        ));
        let other = if matches!(world, World::Market) {
            World::MarketHistory
        } else {
            World::Market
        };
        assert!(matches!(
            open(other, &bytes, budget, 16),
            Err(Error::ContractExportMismatch { .. })
        ));
        assert!(open(World::Broker, &bytes, budget, 16).is_err());
    }
}
