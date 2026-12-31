use crate::{
    CallbackExecutionBinding, Error, HOST_RUNTIME_VERSION, ResourceBudget, WasmCallbackStrategy,
    WasmPluginManager, sandbox::CALLBACK_INTERFACE, sha256_hex,
};
use onlyalpha_domain::{strategy::ReadonlyAccountState, time::OnlyTimestamp};
use onlyalpha_strategy::{
    callback::{
        CallbackStrategy, Candidate, DecisionTime, InstrumentContext, MissingFactor,
        PortfolioContext, StrategyFactor, StrategyFactors, StrategyParameter, StrategySchedule,
        StrategyUniverse, canonical_decimal,
    },
    definition::{CALLBACK_WIT_VERSION, FactorBinding, StrategyDefinition, StrategyInputBinding},
    freeze::{AuthorRevision, BuildEvidence, FreezeError, FreezeInput, FreezeMaterial},
};
use std::{collections::BTreeMap, fmt::Write, path::PathBuf};
use wit_parser::{Resolve, Type, TypeDefKind, WorldItem};

fn wit_type(resolve: &Resolve, ty: Type) -> String {
    match ty {
        Type::S64 => "s64".into(),
        Type::String => "string".into(),
        Type::Id(id) => match &resolve.types[id].kind {
            TypeDefKind::Type(ty) => wit_type(resolve, *ty),
            TypeDefKind::Record(_) | TypeDefKind::Enum(_) | TypeDefKind::Variant(_) => {
                format!("$t{}", id.index())
            }
            TypeDefKind::List(ty) => format!("(list {})", wit_type(resolve, *ty)),
            TypeDefKind::Option(ty) => format!("(option {})", wit_type(resolve, *ty)),
            TypeDefKind::Result(result) => format!(
                "(result {} (error {}))",
                wit_type(resolve, result.ok.unwrap()),
                wit_type(resolve, result.err.unwrap()),
            ),
            other => panic!("unexpected callback type {other:?}"),
        },
        other => panic!("unexpected callback primitive {other:?}"),
    }
}

fn callback_component(schedule: u8) -> Vec<u8> {
    let wit = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/wasm/v2/onlyalpha-strategy.wit");
    let mut resolve = Resolve::default();
    let package = resolve.push_file(&wit).unwrap();
    let package = &resolve.packages[package];
    assert_eq!(package.name.to_string(), CALLBACK_WIT_VERSION);
    let world = &resolve.worlds[package.worlds["callback-strategy"]];
    assert!(world.imports.is_empty());
    assert_eq!(world.exports.len(), 1);
    let interface = package.interfaces["callback"];
    assert!(
        matches!(world.exports.values().next(), Some(WorldItem::Interface { id, .. }) if *id == interface)
    );

    let mut types = String::new();
    for (id, definition) in resolve.types.iter() {
        let (kind, items) = match &definition.kind {
            TypeDefKind::Record(record) => (
                "record",
                record
                    .fields
                    .iter()
                    .map(|field| {
                        format!("(field {:?} {})", field.name, wit_type(&resolve, field.ty))
                    })
                    .collect::<Vec<_>>(),
            ),
            TypeDefKind::Enum(enumeration) => (
                "enum",
                enumeration
                    .cases
                    .iter()
                    .map(|case| format!("{:?}", case.name))
                    .collect(),
            ),
            TypeDefKind::Variant(variant) => (
                "variant",
                variant
                    .cases
                    .iter()
                    .map(|case| {
                        format!(
                            "(case {:?} {})",
                            case.name,
                            wit_type(&resolve, case.ty.unwrap())
                        )
                    })
                    .collect(),
            ),
            _ => continue,
        };
        let index = id.index();
        let name = definition.name.as_ref().unwrap();
        let items = items.join(" ");
        writeln!(types, "(type $t{index}-raw ({kind} {items}))").unwrap();
        writeln!(types, "(export $t{index} {name:?} (type $t{index}-raw))").unwrap();
    }

    let mut functions = String::new();
    for function in resolve.interfaces[interface].functions.values() {
        let name = &function.name;
        write!(functions, "(func $f-{name} ").unwrap();
        for param in &function.params {
            write!(
                functions,
                "(param {:?} {}) ",
                param.name,
                wit_type(&resolve, param.ty)
            )
            .unwrap();
        }
        let result = wit_type(&resolve, function.result.unwrap());
        writeln!(functions, "(result {result}) (canon lift (core func $core {name:?}) (memory $memory) (realloc $realloc)))").unwrap();
        writeln!(functions, "(export {name:?} (func $f-{name}))").unwrap();
    }

    wat::parse_str(format!(
        r#"
        (component
          (component $guest
            (core module $implementation
              (memory (export "memory") 1)
              (global $heap (mut i32) (i32.const 4096))
              (global $called (mut i32) (i32.const 0))
              (data (i32.const 64) "momentum")
              (data (i32.const 80) "0")
              (data (i32.const 96) "AAA.X")
              (data (i32.const 112) "0.25")
              (data (i32.const 128) "decision")
              (data (i32.const 144) "BBB.X")
              (func (export "realloc") (param i32 i32 i32 i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (i32.and (i32.add (global.get $heap) (i32.const 7)) (i32.const -8)))
                (global.set $heap (i32.add (local.get $ptr) (local.get 3)))
                (local.get $ptr))
              (func (export "metadata") (result i32)
                (i32.store (i32.const 0) (i32.const {schedule}))
                (i32.store (i32.const 4) (i32.const 32))
                (i32.store (i32.const 8) (i32.const 1))
                (i32.store (i32.const 32) (i32.const 64))
                (i32.store (i32.const 36) (i32.const 8))
                (i32.const 0))
              (func (export "on-bar") (param $input i32) (result i32)
                (if (global.get $called) (then unreachable))
                (global.set $called (i32.const 1))
                (if (i32.load8_u offset=8 (i32.load offset=32 (local.get $input)))
                  (then
                    (i32.store (i32.const 264) (i32.const 128))
                    (i32.store (i32.const 268) (i32.const 8)))
                  (else
                    (i32.store (i32.const 260) (i32.const 1))
                    (i32.store (i32.const 264) (i32.const 80))
                    (i32.store (i32.const 268) (i32.const 1))
                    (i32.store (i32.const 272) (i32.const 128))
                    (i32.store (i32.const 276) (i32.const 8))))
                (i32.const 256))
              (func (export "on-rebalance") (param $input i32) (result i32)
                (local $candidate-count i32)
                (local.set $candidate-count (i32.load offset=28 (local.get $input)))
                (i32.store (i32.const 260) (i32.const 1))
                (i32.store (i32.const 264) (i32.const 512))
                (i32.store (i32.const 268)
                  (i32.add
                    (i32.ne (local.get $candidate-count) (i32.const 0))
                    (i32.ge_u (local.get $candidate-count) (i32.const 2))))
                (i32.store (i32.const 272) (i32.const 128))
                (i32.store (i32.const 276) (i32.const 8))
                (i32.store (i32.const 512) (i32.const 96))
                (i32.store (i32.const 516) (i32.const 5))
                (i32.store (i32.const 520) (i32.const 112))
                (i32.store (i32.const 524) (i32.const 4))
                (i32.store (i32.const 528) (i32.const 144))
                (i32.store (i32.const 532) (i32.const 5))
                (i32.store (i32.const 536) (i32.const 80))
                (i32.store (i32.const 540) (i32.const 1))
                (i32.const 256)))
            (core instance $core (instantiate $implementation))
            (alias core export $core "memory" (core memory $memory))
            (alias core export $core "realloc" (core func $realloc))
            {types}
            {functions})
          (instance $callback (instantiate $guest))
          (export "{CALLBACK_INTERFACE}" (instance $callback)))
        "#
    ))
    .unwrap()
}

fn definition(wasm: &[u8], schedule: StrategySchedule, alias: &str) -> StrategyDefinition {
    StrategyDefinition::new(
        schedule,
        sha256_hex(wasm),
        BTreeMap::from([(
            alias.into(),
            FactorBinding {
                revision: "b".repeat(64),
                expression_sha256: "c".repeat(64),
            },
        )]),
        BTreeMap::new(),
        StrategyInputBinding {
            universe_sha256: "1".repeat(64),
            bar_semantic_sha256: "2".repeat(64),
            calendar_version: "3".repeat(64),
            visibility_policy_sha256: "4".repeat(64),
        },
    )
    .unwrap()
}

#[test]
fn callback_admission_checks_artifact_and_exact_declaration() {
    let wasm = callback_component(0);
    let budget = ResourceBudget::default();
    let manager = WasmPluginManager::new(budget).unwrap();
    let schedule = StrategySchedule::InstrumentBarClose;
    let frozen = definition(&wasm, schedule, "momentum");
    for (other_schedule, alias) in [
        (StrategySchedule::PortfolioWeeklyClose, "momentum"),
        (schedule, "price"),
    ] {
        let mismatched = definition(&wasm, other_schedule, alias);
        let binding = CallbackExecutionBinding::new(&mismatched, budget).unwrap();
        assert!(matches!(
            manager.load_callback_strategy(mismatched, binding, &wasm, None),
            Err(Error::BindingMismatch { .. })
        ));
    }
    let binding = CallbackExecutionBinding::new(&frozen, budget).unwrap();
    assert!(matches!(
        manager.load_callback_strategy(frozen, binding, &[1], None),
        Err(Error::Sha256Mismatch { .. })
    ));
    let imported = wat::parse_str("(component (import \"external\" (func)))").unwrap();
    let frozen = definition(&imported, schedule, "momentum");
    let binding = CallbackExecutionBinding::new(&frozen, budget).unwrap();
    assert!(matches!(
        manager.load_callback_strategy(frozen, binding, &imported, None),
        Err(Error::ForbiddenImport { .. })
    ));
}

#[test]
fn freeze_material_revalidates_the_component_under_the_original_budget() {
    let source = b"strategy source";
    let wasm = callback_component(0);
    let budget = ResourceBudget::default();
    let manager = WasmPluginManager::new(budget).unwrap();
    let expected = definition(&wasm, StrategySchedule::InstrumentBarClose, "momentum");
    let author = AuthorRevision {
        fingerprint: "a".repeat(64),
        source_sha256: sha256_hex(source),
        schedule: expected.schedule(),
        factor_revisions: BTreeMap::from([("momentum".into(), "b".repeat(64))]),
        params: expected.params().clone(),
        input: expected.input().clone(),
    };
    let build = BuildEvidence {
        fingerprint: "d".repeat(64),
        author_revision: author.fingerprint.clone(),
        source_sha256: author.source_sha256.clone(),
        artifact_sha256: sha256_hex(&wasm),
    };
    let input = || FreezeInput {
        author: &author,
        build: &build,
        source,
        artifact: &wasm,
        factors: expected.factors(),
    };
    let material = FreezeMaterial::prepare(input(), &manager).unwrap();
    assert_eq!(material.definition(), &expected);
    assert_eq!(material.validation().budget(), budget);

    let changed_default = WasmPluginManager::new(ResourceBudget {
        max_fuel_per_call: budget.max_fuel_per_call - 1,
        ..budget
    })
    .unwrap();
    let record = material.validation().to_record();
    let original = CallbackExecutionBinding::from_record(&record).unwrap();
    let verify = |original: &CallbackExecutionBinding| {
        FreezeMaterial::verify(
            input(),
            &expected,
            material.provenance(),
            original,
            &changed_default,
        )
    };
    assert_eq!(verify(&original).unwrap().validation(), &original);
    let mut old_host = record;
    old_host["host_version"] = serde_json::json!("onlyalpha-wasm-host/2.0.0");
    assert!(matches!(
        verify(&CallbackExecutionBinding::from_record(&old_host).unwrap()),
        Err(FreezeError::ArtifactVerification(
            Error::UnsupportedContractVersion { .. }
        ))
    ));

    let portfolio_author = AuthorRevision {
        schedule: StrategySchedule::PortfolioWeeklyClose,
        ..author
    };
    let incompatible_input = FreezeInput {
        author: &portfolio_author,
        build: &build,
        source,
        artifact: &wasm,
        factors: expected.factors(),
    };
    assert!(matches!(
        FreezeMaterial::prepare(incompatible_input, &manager),
        Err(FreezeError::ArtifactVerification(
            Error::BindingMismatch { .. }
        ))
    ));
}

#[test]
fn callback_admission_checks_frozen_host_definition_and_budget_before_compilation() {
    let wasm = callback_component(0);
    let budget = ResourceBudget::default();
    let manager = WasmPluginManager::new(budget).unwrap();
    let schedule = StrategySchedule::InstrumentBarClose;
    let frozen = definition(&wasm, schedule, "momentum");
    let binding = CallbackExecutionBinding::new(&frozen, budget).unwrap();
    let record = binding.to_record();
    assert_eq!(record["host_version"], HOST_RUNTIME_VERSION);
    assert_eq!(record["definition_fingerprint"], frozen.fingerprint());
    let readback = CallbackExecutionBinding::from_record(&record).unwrap();
    let loaded = manager
        .load_callback_strategy(frozen.clone(), readback, &wasm, None)
        .unwrap();
    assert_eq!(loaded.binding(), &binding);
    assert_eq!(loaded.budget(), budget);

    let mut old_host = record.clone();
    old_host["host_version"] = serde_json::json!("onlyalpha-wasm-host/2.0.0");
    let old_host = CallbackExecutionBinding::from_record(&old_host).unwrap();
    assert!(matches!(
        manager.load_callback_strategy(frozen.clone(), old_host, &[], None),
        Err(Error::UnsupportedContractVersion { expected, actual })
            if expected == HOST_RUNTIME_VERSION && actual == "onlyalpha-wasm-host/2.0.0"
    ));

    let other = definition(&wasm, schedule, "price");
    assert!(matches!(
        manager.load_callback_strategy(other, binding.clone(), &[], None),
        Err(Error::BindingMismatch { detail, .. }) if detail.contains("definition fingerprint")
    ));

    let override_budget = ResourceBudget {
        max_fuel_per_call: budget.max_fuel_per_call - 1,
        ..budget
    };
    assert!(matches!(
        manager.load_callback_strategy(frozen.clone(), binding, &[], Some(override_budget)),
        Err(Error::BindingMismatch { detail, .. }) if detail.contains("resource budget")
    ));
    let override_binding = CallbackExecutionBinding::new(&frozen, override_budget).unwrap();
    let changed_default = WasmPluginManager::new(override_budget).unwrap();
    let original_binding = CallbackExecutionBinding::from_record(&record).unwrap();
    assert!(matches!(
        changed_default.load_callback_strategy(frozen.clone(), original_binding, &[], None),
        Err(Error::BindingMismatch { detail, .. }) if detail.contains("resource budget")
    ));
    let loaded = manager
        .load_callback_strategy(
            frozen,
            override_binding.clone(),
            &wasm,
            Some(override_budget),
        )
        .unwrap();
    assert_eq!(loaded.binding(), &override_binding);
    assert_eq!(loaded.budget(), override_budget);
}

#[test]
fn callback_binding_records_require_and_check_every_budget_field() {
    let budget = ResourceBudget::default();
    let manager = WasmPluginManager::new(budget).unwrap();
    let frozen = definition(&[], StrategySchedule::InstrumentBarClose, "momentum");
    let record = CallbackExecutionBinding::new(&frozen, budget)
        .unwrap()
        .to_record();
    for key in [
        "schema_version",
        "definition_fingerprint",
        "host_version",
        "resource_budget",
    ] {
        let mut missing = record.clone();
        missing.as_object_mut().unwrap().remove(key);
        assert!(
            CallbackExecutionBinding::from_record(&missing).is_err(),
            "{key}"
        );
    }
    for (key, value) in record["resource_budget"].as_object().unwrap() {
        let mut missing = record.clone();
        missing["resource_budget"]
            .as_object_mut()
            .unwrap()
            .remove(key);
        assert!(
            matches!(
                CallbackExecutionBinding::from_record(&missing),
                Err(Error::InvalidBudget(_))
            ),
            "{key}"
        );

        let mut changed = record.clone();
        changed["resource_budget"][key] = serde_json::json!(value.as_u64().unwrap() - 1);
        let changed = CallbackExecutionBinding::from_record(&changed).unwrap();
        assert!(
            matches!(
                manager.load_callback_strategy(frozen.clone(), changed, &[], None),
                Err(Error::BindingMismatch { detail, .. }) if detail.contains("resource budget")
            ),
            "{key}"
        );
    }
    let mut invalid = record;
    invalid["resource_budget"]["max_fuel_per_call"] = serde_json::json!(0);
    assert!(matches!(
        CallbackExecutionBinding::from_record(&invalid),
        Err(Error::InvalidBudget(_))
    ));
}

#[test]
fn on_bar_distinguishes_missing_factors_from_zero_target_and_uses_fresh_stores() {
    let wasm = callback_component(0);
    let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
    let frozen = definition(&wasm, StrategySchedule::InstrumentBarClose, "momentum");
    let binding = CallbackExecutionBinding::new(&frozen, manager.default_budget()).unwrap();
    let strategy = manager
        .load_callback_strategy(frozen, binding, &wasm, None)
        .unwrap();
    let time = OnlyTimestamp::from_unix_nanos(100.into());
    let instrument = "AAA.X".parse().unwrap();
    let account = ReadonlyAccountState::new(
        time.clone(),
        "1".parse().unwrap(),
        "2".parse().unwrap(),
        Vec::new(),
    )
    .unwrap();
    let decision_time = DecisionTime {
        as_of: &time,
        visible_until: &time,
        calendar_version: &strategy.definition().input().calendar_version,
    };
    assert_eq!(
        strategy.execution_fingerprint(),
        strategy.binding().fingerprint()
    );
    let for_factor =
        |strategy: &WasmCallbackStrategy, name: &str, factor, visible_until: &OnlyTimestamp| {
            let factors = StrategyFactors::new(BTreeMap::from([(name.into(), factor)]));
            let context = InstrumentContext {
                previous_factors: None,
                condition_triggers: None,
                limit_basis: None,
                time: DecisionTime {
                    visible_until,
                    ..decision_time.clone()
                },
                instrument: &instrument,
                factors: &factors,
                position: None,
                open_orders: &[],
                account: (&account).into(),
                params: strategy.definition().params(),
            };
            let mut context = context;
            let basis = "1".parse().unwrap();
            context.limit_basis = Some(onlyalpha_strategy::limits::LimitBasis {
                close: &basis,
                tick: &basis,
                rules: None,
            });
            assert!(strategy.on_bar(&context).is_err());
            context.limit_basis = None;
            let outcome = strategy.on_bar(&context);
            if let Ok(expected) = &outcome {
                assert_eq!(
                    CallbackStrategy::on_bar(strategy, &context).unwrap(),
                    expected.value
                );
            }
            outcome
        };
    let missing = StrategyFactor::Missing(MissingFactor::Warmup);
    let hold = for_factor(&strategy, "momentum", missing.clone(), &time).unwrap();
    assert!(hold.value.quantity().is_none());

    let budget = ResourceBudget {
        max_fuel_per_call: hold.fuel_consumed - 1,
        ..manager.default_budget()
    };
    let frozen = strategy.definition().clone();
    let binding = CallbackExecutionBinding::new(&frozen, budget).unwrap();
    let limited = manager
        .load_callback_strategy(frozen, binding, &wasm, Some(budget))
        .unwrap();
    assert!(matches!(
        for_factor(&limited, "momentum", missing.clone(), &time),
        Err(Error::FuelExhausted { .. })
    ));

    for _ in 0..2 {
        let target = for_factor(
            &strategy,
            "momentum",
            StrategyFactor::Value("1".parse().unwrap()),
            &time,
        )
        .unwrap();
        assert!(target.value.quantity().unwrap().is_zero());
    }
    assert!(matches!(
        for_factor(
            &strategy,
            "price",
            StrategyFactor::Missing(MissingFactor::MissingInput),
            &time
        ),
        Err(Error::InvalidHostInput(_))
    ));
    let earlier = OnlyTimestamp::from_unix_nanos(99.into());
    assert!(matches!(
        for_factor(&strategy, "momentum", missing, &earlier),
        Err(Error::InvalidHostInput(message)) if message.contains("visibility cutoff")
    ));
    assert_eq!(manager.metrics().active_stores, 0);
}

#[test]
fn on_rebalance_validates_raw_targets_before_omitting_zero_weights() {
    let wasm = callback_component(1);
    let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
    let frozen = definition(&wasm, StrategySchedule::PortfolioWeeklyClose, "momentum");
    let binding = CallbackExecutionBinding::new(&frozen, manager.default_budget()).unwrap();
    let strategy = manager
        .load_callback_strategy(frozen.clone(), binding, &wasm, None)
        .unwrap();
    let time = OnlyTimestamp::from_unix_nanos(100.into());
    let account = ReadonlyAccountState::new(
        time.clone(),
        "1".parse().unwrap(),
        "2".parse().unwrap(),
        Vec::new(),
    )
    .unwrap();
    let equity = "3".parse().unwrap();
    let universe_for = |instruments: &[&str]| {
        let rows = instruments
            .iter()
            .map(|instrument| Candidate {
                instrument: instrument.parse().unwrap(),
                factors: StrategyFactors::new(BTreeMap::from([(
                    "momentum".into(),
                    StrategyFactor::Value("1".parse().unwrap()),
                )])),
            })
            .collect();
        StrategyUniverse::new(strategy.definition().factors().keys().cloned(), rows).unwrap()
    };
    let rebalance = |strategy: &WasmCallbackStrategy, universe: &StrategyUniverse| {
        strategy.on_rebalance(&PortfolioContext {
            time: DecisionTime {
                as_of: &time,
                visible_until: &time,
                calendar_version: &strategy.definition().input().calendar_version,
            },
            universe,
            positions: &[],
            open_orders: &[],
            allocatable_equity: &equity,
            account: (&account).into(),
            params: strategy.definition().params(),
        })
    };
    assert!(
        rebalance(&strategy, &universe_for(&[]))
            .unwrap()
            .value
            .weights()
            .unwrap()
            .is_empty()
    );
    let universe = universe_for(&["AAA.X", "BBB.X"]);
    assert!(universe.rank_descending("unknown").is_err());
    let mixed = rebalance(&strategy, &universe).unwrap().value;
    let omitted = rebalance(&strategy, &universe_for(&["AAA.X"]))
        .unwrap()
        .value;
    let rust_target =
        onlyalpha_strategy::callback::PortfolioDecision::target_weights_unlisted_zero(
            &universe,
            vec![onlyalpha_strategy::callback::TargetWeight {
                instrument: "AAA.X".parse().unwrap(),
                weight: "0.2500".parse().unwrap(),
            }],
            "decision",
        )
        .unwrap();
    assert_eq!(mixed, omitted);
    assert_eq!(mixed, rust_target);
    assert_eq!(mixed.weights().unwrap()[0].weight.fractional_precision(), 2);
    assert_eq!(
        rust_target.weights().unwrap()[0]
            .weight
            .fractional_precision(),
        2
    );
    for instruments in [&["BBB.X"][..], &["AAA.X", "CCC.X"][..]] {
        assert!(matches!(
            rebalance(&strategy, &universe_for(instruments)),
            Err(Error::InvalidGuestOutput(message)) if message.contains("outside the candidate universe")
        ));
    }

    let budget = ResourceBudget {
        max_output_items: 1,
        ..manager.default_budget()
    };
    let binding = CallbackExecutionBinding::new(&frozen, budget).unwrap();
    let bounded = manager
        .load_callback_strategy(frozen, binding, &wasm, Some(budget))
        .unwrap();
    assert!(matches!(
        rebalance(&bounded, &universe),
        Err(Error::InvalidGuestOutput(message)) if message.contains("target count exceeds 1")
    ));
}

#[test]
fn strategy_definition_exposes_the_same_decimal_before_and_after_readback() {
    let base = definition(&[], StrategySchedule::InstrumentBarClose, "momentum");
    let frozen = StrategyDefinition::new(
        base.schedule(),
        base.artifact_sha256().to_owned(),
        base.factors().clone(),
        BTreeMap::from([(
            "threshold".into(),
            StrategyParameter::Decimal("0.2500".parse().unwrap()),
        )]),
        base.input().clone(),
    )
    .unwrap();
    let mut record = frozen.to_record();
    let readback = StrategyDefinition::from_record(&record).unwrap();
    assert_eq!(readback.fingerprint(), frozen.fingerprint());
    for definition in [&frozen, &readback] {
        let StrategyParameter::Decimal(value) = &definition.params()["threshold"] else {
            panic!("threshold must remain a decimal");
        };
        assert_eq!(value.fractional_precision(), 2);
    }
    record["params"]["threshold"]["decimal"] = serde_json::json!("0.2500");
    assert!(StrategyDefinition::from_record(&record).is_err());
}

#[test]
fn callback_decimals_use_the_same_bounds_as_the_wasm_wire() {
    use crate::contract::parse_guest_domain_decimal;

    for (text, expected) in [
        ("-0.000", Some("0")),
        ("0.10000000000000", Some("0.1")),
        ("1E-12", Some("0.000000000001")),
        ("1E-13", None),
        ("1E+27", Some("1000000000000000000000000000")),
        ("1E+28", None),
        ("1000000000000000000000000000.1", None),
    ] {
        let value = text.parse().unwrap();
        assert_eq!(canonical_decimal(&value).as_deref(), expected, "{text}");
        if let Some(encoded) = expected {
            assert_eq!(parse_guest_domain_decimal(encoded, "test").unwrap(), value);
        }
    }
}
