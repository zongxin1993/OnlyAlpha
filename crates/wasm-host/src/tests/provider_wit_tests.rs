use std::collections::BTreeSet;
use std::path::PathBuf;
use wit_parser::{Handle, Resolve, Type, TypeDefKind, WorldItem};

fn contract() -> (Resolve, wit_parser::PackageId) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../contracts/wasm/v3");
    let mut resolve = Resolve::default();
    let (package, _) = resolve.push_dir(&path).expect("provider WIT package");
    (resolve, package)
}

#[test]
fn provider_worlds_link_only_their_named_interfaces() {
    let (resolve, package) = contract();
    let package = &resolve.packages[package];
    assert_eq!(package.name.to_string(), "onlyalpha:provider@1.0.0");
    assert_eq!(package.worlds.len(), 12);
    let authority = package.interfaces["authority"];
    let resources: BTreeSet<_> = resolve.interfaces[authority]
        .types
        .iter()
        .filter(|(_, id)| matches!(resolve.types[**id].kind, TypeDefKind::Resource))
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(
        resources,
        BTreeSet::from([
            "source-read",
            "source-record",
            "broker-read",
            "broker-submit",
            "broker-cancel",
            "broker-reconcile",
        ])
    );
    assert!(resolve.interfaces[authority].functions.is_empty());
    for (world_name, exported, imports_authority) in [
        ("market-provider", "market", false),
        ("market-history-provider", "market-history", false),
        ("frozen-source-v1", "frozen-history", false),
        ("frozen-source-verifier-v1", "frozen-verification", false),
        ("frozen-reference-v1", "frozen-reference-history", false),
        (
            "frozen-reference-verifier-v1",
            "frozen-reference-verification",
            false,
        ),
        ("data-source-provider", "source", true),
        ("broker-provider", "broker", true),
        ("broker-verifier", "broker-verification", false),
        (
            "source-lookup-verifier",
            "source-lookup-verification",
            false,
        ),
        (
            "source-reference-verifier",
            "source-reference-verification",
            false,
        ),
        ("source-daily-verifier", "source-daily-verification", false),
    ] {
        let world = &resolve.worlds[package.worlds[world_name]];
        assert_eq!(
            world.imports.len(),
            usize::from(imports_authority),
            "{world_name}"
        );
        if imports_authority {
            assert!(matches!(
                world.imports.values().next(),
                Some(WorldItem::Interface { id, .. }) if *id == authority
            ));
        }
        assert_eq!(world.exports.len(), 1, "{world_name}");
        let interface = package.interfaces[exported];
        assert!(matches!(
            world.exports.values().next(),
            Some(WorldItem::Interface { id, .. }) if *id == interface
        ));
        if world_name.ends_with("-verifier") || world_name.ends_with("-verifier-v1") {
            assert!(
                resolve.interfaces[interface].types.values().all(|id| {
                    !matches!(
                        resolve.types[*id].kind,
                        TypeDefKind::Resource | TypeDefKind::Handle(_)
                    )
                }),
                "{world_name}"
            );
        }
    }
}

fn type_name(resolve: &Resolve, ty: Type) -> String {
    let Type::Id(id) = ty else {
        return format!("{ty:?}").to_ascii_lowercase();
    };
    let definition = &resolve.types[id];
    if let Some(name) = &definition.name {
        return name.clone();
    }
    let inner = |ty| type_name(resolve, ty);
    match &definition.kind {
        TypeDefKind::Type(ty) => inner(*ty),
        TypeDefKind::Handle(Handle::Borrow(resource)) => {
            format!("borrow<{}>", inner(Type::Id(*resource)))
        }
        TypeDefKind::Handle(Handle::Own(resource)) => inner(Type::Id(*resource)),
        TypeDefKind::List(ty) => format!("list<{}>", inner(*ty)),
        TypeDefKind::Option(ty) => format!("option<{}>", inner(*ty)),
        TypeDefKind::Tuple(tuple) => format!(
            "tuple<{}>",
            tuple
                .types
                .iter()
                .map(|ty| inner(*ty))
                .collect::<Vec<_>>()
                .join(",")
        ),
        TypeDefKind::Result(result) => format!(
            "result<{},{}>",
            result.ok.map(inner).unwrap_or_else(|| "_".into()),
            result.err.map(inner).unwrap_or_else(|| "_".into())
        ),
        other => panic!("unnamed provider WIT type: {other:?}"),
    }
}

#[test]
fn provider_functions_preserve_their_arguments_results_and_resource_borrows() {
    let (resolve, package) = contract();
    let package = &resolve.packages[package];
    for (interface, expected) in [
        ("market", MARKET_SIGNATURES),
        ("source", SOURCE_SIGNATURES),
        ("broker", BROKER_SIGNATURES),
    ] {
        let actual = resolve.interfaces[package.interfaces[interface]]
            .functions
            .values()
            .map(|function| {
                let args = function
                    .params
                    .iter()
                    .map(|param| type_name(&resolve, param.ty))
                    .collect::<Vec<_>>()
                    .join(",");
                let result = function
                    .result
                    .map(|ty| type_name(&resolve, ty))
                    .unwrap_or_else(|| "_".into());
                format!("{}({args})->{result}", function.name)
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(
            actual,
            expected.iter().map(|row| (*row).into()).collect(),
            "{interface}"
        );
    }
}

const MARKET_SIGNATURES: &[&str] = &[
    "[method]equity-reference-set.fingerprint(borrow<equity-reference-set>)->sha256",
    "[method]equity-reference-set.resolve(borrow<equity-reference-set>,instrument-id,trading-day)->result<resolved-equity,market-error>",
    "equity-references(list<equity-reference>)->result<equity-reference-set,market-error>",
    "equity-rules-version(trading-day)->result<string,market-error>",
    "compile-equity(borrow<equity-reference-set>,instrument-id,trading-day,string)->result<equity-policy,market-error>",
    "equity-settlement(borrow<equity-reference-set>,instrument-id,trading-day,string,calendar)->result<settlement-dates,market-error>",
    "[method]crypto-reference.fingerprint(borrow<crypto-reference>)->sha256",
    "[method]crypto-reference.resolve(borrow<crypto-reference>,instrument-id,instant)->result<crypto-reference-view,market-error>",
    "[method]crypto-binding.fingerprint(borrow<crypto-binding>)->sha256",
    "[method]crypto-binding.compile(borrow<crypto-binding>,instrument-id,instant)->result<crypto-policy,market-error>",
    "[method]crypto-policy.description(borrow<crypto-policy>)->compiled-crypto",
    "[method]crypto-policy.validate-limit(borrow<crypto-policy>,decimal,decimal)->result<_,market-error>",
    "[method]crypto-policy.margin-at(borrow<crypto-policy>,decimal)->result<margin-requirement,market-error>",
    "load-crypto-reference(reference-document)->result<crypto-reference,market-error>",
    "bind-spot(borrow<crypto-reference>,fee-rates)->result<crypto-binding,market-error>",
    "bind-usdm(borrow<crypto-reference>,borrow<crypto-reference>,derivative-settings,fee-rates)->result<crypto-binding,market-error>",
    "continuous-calendar(string,string)->result<calendar,market-error>",
    "[method]equity-fee-composition.catalog(borrow<equity-fee-composition>)->fee-catalog",
    "[method]equity-fee-composition.fingerprint(borrow<equity-fee-composition>)->sha256",
    "[method]equity-fee-composition.bind(borrow<equity-fee-composition>,fee-subject,trading-day)->result<fee-binding,market-error>",
    "equity-fees(string,broker-fee-contract,list<fee-schedule>,string)->result<equity-fee-composition,market-error>",
    "crypto-fees(borrow<crypto-binding>,broker-fee-contract,list<fee-schedule>)->result<fee-catalog,market-error>",
    "[method]spot-simulation.binding(borrow<spot-simulation>)->spot-model-binding",
    "[method]spot-simulation.quote(borrow<spot-simulation>,price,quantity,simulation-context)->result<simulation-quote,market-error>",
    "[method]spot-simulation.admit(borrow<spot-simulation>,spot-order,price,simulation-context)->result<simulation-admission,market-error>",
    "[method]spot-simulation.fill(borrow<spot-simulation>,spot-order,price,quantity,simulation-context,string)->result<simulation-fill,market-error>",
    "[method]spot-rules.snapshot(borrow<spot-rules>)->spot-rule-snapshot",
    "[method]spot-rules.model-instrument(borrow<spot-rules>)->result<spot-instrument-model,market-error>",
    "load-spot-rules(spot-symbol-evidence)->result<spot-rules,market-error>",
    "bind-spot-simulation(borrow<spot-rules>,spot-model-config)->result<spot-simulation,market-error>",
    "metadata()->declaration",
];

const SOURCE_SIGNATURES: &[&str] = &[
    "[method]operation.step(borrow<operation>,step-input,borrow<source-read>,option<borrow<source-record>>)->result<progress,source-error>",
    "[method]source-session.profile(borrow<source-session>)->source-profile",
    "[method]source-session.trading-calendar(borrow<source-session>)->option<calendar>",
    "[method]source-session.historical-day-semantic(borrow<source-session>)->option<tuple<bar-semantic,history-policy>>",
    "[method]source-session.day-queries(borrow<source-session>,day-history)->result<list<daily-query>,source-error>",
    "[method]source-session.replay-day(borrow<source-session>,day-history,list<daily-observation>,instant)->result<daily-result,source-error>",
    "[method]source-session.start(borrow<source-session>,operation-request,borrow<source-read>)->result<operation,source-error>",
    "metadata()->declaration",
    "validate-config(configuration)->result<source-profile,source-error>",
    "create(configuration)->result<source-session,source-error>",
    "normalize-reference(reference-input)->result<captured-reference,source-error>",
    "normalize-usdm-source-row(usdm-source-input)->result<source-cut-row,source-error>",
];

const BROKER_SIGNATURES: &[&str] = &[
    "[method]operation.read-step(borrow<operation>,step-input,borrow<broker-read>)->result<progress,broker-error>",
    "[method]operation.submit-step(borrow<operation>,step-input,borrow<broker-submit>)->result<progress,broker-error>",
    "[method]operation.cancel-step(borrow<operation>,step-input,borrow<broker-cancel>)->result<progress,broker-error>",
    "[method]operation.reconcile-step(borrow<operation>,step-input,borrow<broker-reconcile>)->result<progress,broker-error>",
    "[method]broker-session.preflight(borrow<broker-session>,command)->result<_,broker-error>",
    "[method]broker-session.start-read(borrow<broker-session>,read-request,read-context,borrow<broker-read>)->result<operation,broker-error>",
    "[method]broker-session.start-submit(borrow<broker-session>,command,borrow<broker-submit>)->result<operation,broker-error>",
    "[method]broker-session.start-cancel(borrow<broker-session>,command,command,string,borrow<broker-cancel>)->result<operation,broker-error>",
    "[method]broker-session.start-reconcile(borrow<broker-session>,command,discovery-context,borrow<broker-reconcile>)->result<operation,broker-error>",
    "[method]broker-session.start-synchronize(borrow<broker-session>,synchronization-input,borrow<broker-reconcile>)->result<operation,broker-error>",
    "[method]broker-session.restore-observations(borrow<broker-session>,replay-batch,borrow<broker-reconcile>)->result<observed-facts,broker-error>",
    "metadata()->declaration",
    "validate-config(configuration)->result<_,broker-error>",
    "create(configuration)->result<broker-session,broker-error>",
];

#[test]
fn pending_dispatch_and_market_data_have_distinct_typed_return_paths() {
    let (resolve, package) = contract();
    let interfaces = &resolve.packages[package].interfaces;
    for (interface, name, expected) in [
        (
            "authority",
            "transport-error",
            "denied unavailable timed-out stopped outcome-unknown",
        ),
        ("authority", "frame-kind", "text binary"),
        (
            "authority",
            "transport-result",
            "http(response) opened(u32) stream-message(stream-frame) stream-ended sent closed clock(s64) failed(transport-error)",
        ),
        ("market", "equity-tick-rounding", "half-up-to-tick"),
        (
            "market",
            "equity-price-cage",
            "realtime-quote-authority-unavailable",
        ),
        (
            "market",
            "error-kind",
            "invalid unsupported unavailable not-found conflict resource-limit",
        ),
        ("market", "fee-term-kind", "fixed rate per-unit"),
        ("market", "fee-basis-kind", "notional quantity contracts"),
        (
            "market",
            "simulation-admission",
            "accepted(simulation-accepted) rejected(simulation-rejected)",
        ),
        (
            "broker",
            "error-kind",
            "invalid unsupported denied unavailable timeout evidence conflict stopped resource-limit",
        ),
        (
            "broker",
            "dispatch-result",
            "received(receipt) rejected(receipt) unknown",
        ),
        (
            "broker",
            "presence",
            "present(order-view) absent-proven inconclusive",
        ),
        (
            "broker",
            "operation-result",
            "reading(observed-read) sent(dispatch-claim) discovered(discovery) synchronized(synchronization-observation)",
        ),
        (
            "broker",
            "read-result",
            "connection(connection) snapshots(list<snapshot>) orders(list<order-view>) trade-query(list<fact>) fees(list<fee-evidence>) finished",
        ),
        (
            "broker",
            "read-proof",
            "venue(list<receipt>) no-tracked-submits(journal-prefix) local-state",
        ),
        (
            "source",
            "stream-event",
            "recovering ready closed(delivered-bar) preview(delivered-bar) lost(source-error)",
        ),
        (
            "source",
            "step-input",
            "next transport(completion) recorded(confirmed-observation) recording-finished",
        ),
        (
            "broker",
            "observed-action",
            "rest(rest-action) subscription(string) websocket(stream-action)",
        ),
        (
            "source",
            "error-kind",
            "invalid unsupported unavailable timeout evidence gap conflict refresh-required stopped resource-limit",
        ),
        (
            "source",
            "trade-baseline",
            "required recorded(recorded-trade) proven-empty(receipt)",
        ),
        (
            "source",
            "trade-coverage",
            "observed-window exact-suffix(tuple<s64,s64>)",
        ),
        ("source", "probe-status", "ready failed unavailable"),
        (
            "source",
            "probe-target",
            "spot-symbol(string) instrument(instrument-id)",
        ),
        (
            "source",
            "reference-scope",
            "spot(spot-reference-scope) usdm(usdm-reference-scope)",
        ),
        (
            "source",
            "reference-role",
            "spot-exchange-info spot-execution-rules usdm-exchange-info usdm-funding-info usdm-leverage-brackets usdm-account",
        ),
        (
            "source",
            "operation-request",
            "instruments(list<string>) quotes(list<string>) history(market-history) stream-bars(tuple<market-history,option<s64>>) spot-facts(tuple<instrument,spot-fact-family>) spot-trade-history(spot-trade-window) spot-trade-suffix(spot-trade-suffix) spot-trade-stream(spot-trade-stream) spot-reference-price(instrument) temporary-history(market-history) temporary-stream(tuple<market-history,bar>) historical-securities(security-scope) historical-calendar(historical-calendar-request) fetch-day(daily-query) usdm-history(usdm-history-request) capture-spot-reference(spot-capture-request) fetch-usdm-public-reference probe(probe-target)",
        ),
    ] {
        let id = resolve.interfaces[interfaces[interface]].types[name];
        let cases = match &resolve.types[id].kind {
            TypeDefKind::Enum(enumeration) => enumeration
                .cases
                .iter()
                .map(|case| case.name.clone())
                .collect::<Vec<_>>(),
            TypeDefKind::Variant(variant) => variant
                .cases
                .iter()
                .map(|case| match case.ty {
                    Some(ty) => format!("{}({})", case.name, type_name(&resolve, ty)),
                    None => case.name.clone(),
                })
                .collect(),
            other => panic!("{interface}/{name} should be an enum or a variant, got {other:?}"),
        };
        assert_eq!(cases.join(" "), expected, "{interface}/{name}");
    }
}

#[test]
fn provider_evidence_records_preserve_their_scope_identity_and_original_bytes() {
    let (resolve, package) = contract();
    let interfaces = &resolve.packages[package].interfaces;

    for (interface, name, expected) in [
        (
            "authority",
            "http-request",
            "route:string method:method query:list<tuple<string,string>> body:list<u8>",
        ),
        (
            "authority",
            "completion",
            "id:request-id outcome:transport-result",
        ),
        (
            "authority",
            "response",
            "status:u16 received-at-ns:s64 retry-after-ms:option<u64> bytes:list<u8>",
        ),
        ("authority", "receipt", "sequence:u64 sha256:string"),
        (
            "authority",
            "stream-frame",
            "kind:frame-kind received-at-ns:s64 bytes:list<u8>",
        ),
        (
            "market",
            "reference-document",
            "resource-id:string kind:crypto-reference-kind bytes:list<u8> original-sha256:sha256 reference-fingerprint:sha256",
        ),
        (
            "market",
            "simulation-provenance",
            "rules-fingerprint:sha256 reference:price exact-notional:decimal at-ns:u64 cause:sha256",
        ),
        (
            "market",
            "fee-term",
            "kind:fee-term-kind basis:option<fee-basis-kind> amount:decimal",
        ),
        (
            "market",
            "equity-position-policy",
            "mode:position-mode allow-flip:bool short-selling:bool",
        ),
        (
            "market",
            "equity-policy",
            "instrument:instrument-id day:trading-day rules-version:string compiler-fingerprint:sha256 reference-fingerprint:sha256 fingerprint:sha256 suspended:bool currency:string contract-multiplier:decimal settlement:settlement-policy previous-close:decimal price-limit-rate:decimal lower-price:price upper-price:price tick:decimal tick-rounding:equity-tick-rounding minimum-buy:decimal buy-increment:decimal sell-increment:decimal round-lot:decimal odd-lot-liquidation:bool odd-lot-full-available-only:bool position:equity-position-policy dynamic-price-cage:equity-price-cage session-profile:string timezone:string sessions:list<session>",
        ),
        (
            "market",
            "spot-order",
            "order:string client:string instrument:instrument-id runtime:string account:string cluster:string side:string mode:position-mode position-side:string effect:string order-type:string limit-price:option<price> quantity:quantity filled:quantity remaining:quantity fill-count:string cumulative-price-quantity:decimal installed-fee-binding:option<order-policy-binding>",
        ),
        (
            "market",
            "order-policy-binding",
            "subject:order-fee-subject product:string product-version:string market-pack:versioned-identity broker-contract:broker-fee-identity applicability:order-fee-scope fixed:list<fixed-schedule> effective:list<effective-family> currency:currency bound-at-ns:u64 fingerprint:sha256",
        ),
        (
            "market",
            "fee-identity",
            "namespace:string authority:string family:string version:string schedule-fingerprint:sha256 rule:string rule-fingerprint:sha256 calculation-scope:string resolution:string direction:string fee-type:string",
        ),
        (
            "market",
            "simulation-accepted",
            "binding:order-policy-binding estimate:order-fee-estimate funding:funding-plan fee-budget:decimal gross-notional:money settlement:settlement-policy provenance:simulation-provenance native-binding:fee-binding native-estimate:native-fee-estimate",
        ),
        (
            "source",
            "daily-observation",
            "query:daily-query producer-started:instant received-at:instant original-sha256:sha256 bytes:list<u8>",
        ),
        (
            "source",
            "factor-basis",
            "instrument:instrument-id anchor:option<trading-day> anchor-factor:decimal factors:list<tuple<trading-day,decimal>>",
        ),
        (
            "source",
            "daily-result",
            "bars:list<bar> trading-calendar:calendar security:daily-security factor-basis:option<factor-basis> normalized-fingerprint:sha256 bar-query:daily-query",
        ),
        (
            "source",
            "spot-trade-suffix",
            "instrument:instrument first-id:s64 last-id:s64",
        ),
        (
            "source",
            "usdm-source-input",
            "instrument:instrument-id data-version:string source-sequence:s64 received-at:instant kind:usdm-source-kind raw:list<u8> raw-sha256:sha256",
        ),
        (
            "source",
            "probe-declaration",
            "version:u32 defaults:probe-default user-selectable:bool required-checks:list<probe-check-kind>",
        ),
        (
            "source",
            "probe-result",
            "target:probe-target started-ns:s64 completed-ns:s64 status:option<probe-status> checks:list<probe-check>",
        ),
        (
            "source",
            "spot-capture-request",
            "symbols:list<string> captured-at:instant",
        ),
        (
            "source",
            "spot-reference-scope",
            "environment:string request:spot-capture-request",
        ),
        (
            "source",
            "usdm-reference-scope",
            "captured-at:instant coverage-start:instant coverage-end:option<instant>",
        ),
        (
            "source",
            "reference-input",
            "scope:reference-scope inputs:list<reference-part>",
        ),
        (
            "source",
            "reference-part",
            "role:reference-role source-ref:string request-parameters:list<tuple<string,string>> original-sha256:sha256 bytes:list<u8>",
        ),
        (
            "broker",
            "command",
            "scope:scope id:string order:string client:string body:command-body",
        ),
        (
            "broker",
            "checkpoint",
            "binding:sha256 journal-length:u64 journal-sha256:sha256 observation-length:u64 observation-sha256:sha256",
        ),
        (
            "broker",
            "observation",
            "binding:sha256 sequence:u64 previous:sha256 action:observed-action status:u16 at-ns:s64 bytes:list<u8> sha:sha256",
        ),
        (
            "broker",
            "rest-action",
            "verb:method path:string public-parameters:attributes original-command:option<command> retry-after-ms:option<u64>",
        ),
        (
            "broker",
            "stream-action",
            "subscription:u64 epoch:u64 journal:journal-prefix",
        ),
        (
            "broker",
            "replay-batch",
            "frozen:checkpoint preceding-observation:option<receipt> journal-prefixes:list<journal-prefix> commands:list<journal-command> observations:list<observation> final-batch:bool",
        ),
        (
            "broker",
            "dispatch-claim",
            "original:command request-id:option<request-id> outcome:dispatch-result",
        ),
        (
            "broker",
            "observed-read",
            "evidence:read-proof value:read-result",
        ),
        (
            "broker",
            "discovery",
            "original:command journal:journal-prefix receipts:list<receipt> as-of:u64 economic-through-ns:option<integer> presence:presence facts:list<fact>",
        ),
        (
            "broker",
            "synchronization-observation",
            "input:synchronization-input account:account-proof open-orders-evidence:list<receipt> open-orders:list<order-view> orders:list<tracked-order>",
        ),
    ] {
        let id = resolve.interfaces[interfaces[interface]].types[name];
        let TypeDefKind::Record(record) = &resolve.types[id].kind else {
            panic!("{interface}/{name} should be a record");
        };
        let fields = record
            .fields
            .iter()
            .map(|field| format!("{}:{}", field.name, type_name(&resolve, field.ty)))
            .collect::<Vec<_>>();
        assert_eq!(fields.join(" "), expected, "{interface}/{name}");
    }

    let market = &resolve.interfaces[interfaces["market"]];
    let usdm = &market.functions["bind-usdm"];
    assert_eq!(usdm.params[0].name, "public-reference");
    assert_eq!(usdm.params[1].name, "account-reference");
    let broker = &resolve.interfaces[interfaces["broker"]];
    let cancel = &broker.functions["[method]broker-session.start-cancel"];
    assert_eq!(cancel.params[1].name, "cancel");
    assert_eq!(cancel.params[2].name, "target");
}

#[test]
fn provider_numeric_and_identity_types_keep_their_concrete_representation() {
    let (resolve, package) = contract();
    let interfaces = &resolve.packages[package].interfaces;
    for (interface, name, expected) in [
        ("authority", "request-id", Type::U32),
        ("market", "decimal", Type::String),
        ("market", "instant", Type::String),
        ("market", "trading-day", Type::String),
        ("market", "sha256", Type::String),
        ("source", "decimal", Type::String),
        ("source", "integer", Type::String),
        ("broker", "decimal", Type::String),
        ("broker", "integer", Type::String),
    ] {
        let definition = &resolve.types[resolve.interfaces[interfaces[interface]].types[name]];
        assert!(
            matches!(definition.kind, TypeDefKind::Type(actual) if actual == expected),
            "{interface}/{name} should use {expected:?}"
        );
    }
    for (interface, name) in [
        ("market", "price"),
        ("market", "quantity"),
        ("source", "amount"),
        ("broker", "amount"),
    ] {
        let declared = &resolve.interfaces[interfaces[interface]].types;
        let definition = &resolve.types[declared[name]];
        assert!(
            matches!(&definition.kind, TypeDefKind::Tuple(tuple)
                if tuple.types == [Type::Id(declared["decimal"]), Type::U8]),
            "{interface}/{name} should preserve decimal text and precision"
        );
    }
}
