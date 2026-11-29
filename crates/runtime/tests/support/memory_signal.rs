//! Signal graph fixture using native operators and predicates.
use onlyalpha_calculation::{
    Definition, Graph, ImplementationArtifact, native_operators::OperatorCalculation,
    native_predicates::PredicateCalculation,
};
use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBar, time::OnlyTimestamp};
use onlyalpha_strategy::{NodeDescriptor, Program, ProgramNodes, Revision, Scope, SignalBinding};
use serde_json::{Value, json};
use std::collections::BTreeMap;
const BARS: &str = include_str!("../../../../test-data/strategy/decisions-v2.jsonl");
pub fn bar(index: u64, price: &str) -> OnlyBar {
    let mut value: Value =
        serde_json::from_str::<Value>(BARS.lines().next().unwrap()).unwrap()["record"].clone();
    for f in ["open", "high", "low", "close"] {
        value[f]["value"] = json!(price);
    }
    for f in ["bar_start", "bar_end", "ts_event", "ts_init"] {
        let stamp = OnlyTimestamp::from_datetime(value[f].as_str().unwrap().parse().unwrap());
        value[f] = json!(
            OnlyTimestamp::from_unix_nanos(
                stamp.unix_nanos() + i64::try_from(index - 1).unwrap() * 60_000_000_000i64
            )
            .to_datetime_exact()
            .unwrap()
            .to_string()
        );
    }
    OnlyBar::from_record(&value).unwrap()
}
pub fn executor() -> onlyalpha_strategy::Executor<ProgramNodes> {
    let (program, nodes) = parts();
    onlyalpha_strategy::Executor::new(program, nodes).unwrap()
}
pub fn parts() -> (Program, ProgramNodes) {
    let artifact = ImplementationArtifact::new("bin/test-runner", &"f".repeat(64)).unwrap();
    let root = OperatorCalculation::resolve(
        "onlyalpha.operator.rolling_mean",
        "3",
        &json!({"period":{"type":"INTEGER","value":2}}),
        &json!({"value":{"node_fingerprint":null,"output_name":"value","source":"bar.close"}}),
    )
    .unwrap();
    let mut products = vec![root.definition().clone()];
    let mut descriptors = vec![];
    let mut signals = vec![];
    for (compare, terminal, threshold) in [
        ("ge", "eligibility", "0.00"),
        ("gt", "entry_signal", "2.50"),
        ("lt", "exit_signal", "2.50"),
    ] {
        let predicate=PredicateCalculation::resolve(&format!("onlyalpha.predicate.internal.compare.{compare}.decimal.literal"),"1",&json!({"literal":{"type":"DECIMAL","value":threshold}}),&json!({"left":{"node_fingerprint":native(root.definition()).fingerprint(),"output_name":"value","source":null}})).unwrap();
        let leaf=PredicateCalculation::resolve(&format!("onlyalpha.predicate.internal.terminal.{terminal}"),"1",&json!({}),&json!({"value":{"node_fingerprint":native(predicate.definition()).fingerprint(),"output_name":"value","source":null}})).unwrap();
        signals
            .push(SignalBinding::new(&native(leaf.definition()).fingerprint(), "value").unwrap());
        for p in [predicate, leaf] {
            let manifest = p.implementation_manifest("TRADING", &artifact).unwrap();
            descriptors.push(NodeDescriptor {
                definition: native(p.definition()),
                native_definition: p.definition().fingerprint(),
                implementation: manifest["implementation_fingerprint"]
                    .as_str()
                    .unwrap()
                    .into(),
                state_capability: "STATELESS".into(),
                checkpoint_schema: None,
            });
            products.push(p.definition().clone());
        }
    }
    let manifest = root.implementation_manifest("TRADING", &artifact).unwrap();
    descriptors.push(NodeDescriptor {
        definition: native(root.definition()),
        native_definition: root.definition().fingerprint(),
        implementation: manifest["implementation_fingerprint"]
            .as_str()
            .unwrap()
            .into(),
        state_capability: root.state_capability().into(),
        checkpoint_schema: root.checkpoint_schema_version(),
    });
    let graph = Graph::new(products.iter().map(|p| (native(p), None)).collect()).unwrap();
    let first = bar(1, "1.00");
    let recipe = onlyalpha_market_data::construction::OnlyConstructionRecipe::native(
        first.bar_type().semantic().clone(),
    );
    let revision = Revision::new(
        vec![first.instrument_id().clone()],
        first.bar_type().semantic().clone(),
        recipe,
        graph,
        descriptors,
        signals.try_into().unwrap(),
    )
    .unwrap();
    let program = Program::new(
        revision,
        Scope {
            engine: "engine".parse().unwrap(),
            runtime: "runtime".parse().unwrap(),
            cluster: "cluster".parse().unwrap(),
        },
        &"a".repeat(64),
        &"c".repeat(64),
        &"b".repeat(64),
    )
    .unwrap();
    let definitions = products
        .into_iter()
        .map(|p| (native(&p).fingerprint(), p))
        .collect::<BTreeMap<_, _>>();
    let nodes = ProgramNodes::new(program.clone(), definitions, &artifact).unwrap();
    (program, nodes)
}
fn native(p: &onlyalpha_calculation::product::Definition) -> Definition {
    let mut r = p.to_record();
    r["schema_version"] = json!(3);
    Definition::from_record(&r).unwrap()
}
