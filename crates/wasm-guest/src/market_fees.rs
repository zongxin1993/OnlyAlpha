//! Conversion between the WIT fee values and the existing Fee-owned record API.
use crate::market::exports::onlyalpha::provider::market::*;
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, MarketError>;

pub fn subject_record(subject: &FeeSubject) -> Value {
    let ctx = &subject.context;
    json!({
        "engine":ctx.engine,"runtime":ctx.runtime,"account":ctx.account,"broker":ctx.broker,
        "gateway":ctx.gateway,"generation":ctx.generation,"runtime_kind":ctx.runtime_kind,
        "cluster":ctx.cluster,"revision":ctx.revision,"instrument":ctx.instrument,
        "market":ctx.market,"venue":ctx.venue,"instrument_class":ctx.instrument_class,
        "currency":{"schema_version":1,"code":ctx.currency.code,"precision":ctx.currency.precision,
            "currency_type":ctx.currency.kind},
        "side":ctx.side,"offset":ctx.offset,"order":subject.order,
    })
}

pub fn contract_record(contract: BrokerFeeContract) -> Value {
    json!({
        "id":contract.id,"version":contract.version,"broker":contract.broker,
        "account":contract.account,"families":contract.families,
    })
}

pub fn schedule_record(schedule: FeeSchedule) -> Value {
    let (namespace, scope) = match schedule.scope {
        FeeScope::Market(scope) => (
            "MARKET",
            json!({
                "market":scope.market,"venue":scope.venue,"instrument_class":scope.instrument_class,
                "currency":scope.currency,
            }),
        ),
        FeeScope::Broker(scope) => (
            "BROKER",
            json!({
                "broker":scope.broker,"account":scope.account,"currency":scope.currency,
            }),
        ),
    };
    let rules : Vec<_> = schedule.rules.into_iter().map(|rule| {
        let terms: Vec<_> = rule.terms.into_iter().map(|term| {
            let kind = match term.kind {
                FeeTermKind::Fixed => "FIXED",
                FeeTermKind::Rate => "RATE",
                FeeTermKind::PerUnit => "PER_UNIT",
            };
            let basis = term.basis.map(|basis| match basis {
                FeeBasisKind::Notional => "NOTIONAL",
                FeeBasisKind::Quantity => "QUANTITY",
                FeeBasisKind::Contracts => "CONTRACTS",
            });
            let mut record = json!({"kind":kind,"amount":term.amount});
            if let Some(basis) = basis {
                record["basis"] = json!(basis);
            }
            record
        }).collect();
        json!({
            "id":rule.id,"type":rule.family_type,"authority":rule.authority,
            "direction":rule.direction,"scope":rule.scope,"resolution":rule.resolution,
            "terms":terms,"minimum":rule.minimum,"maximum":rule.maximum,"quantum":rule.quantum,
            "rounding":rule.rounding,"pipeline":rule.pipeline,"side":rule.side,"offset":rule.offset,
            "liquidity":rule.liquidity,
        })
    }).collect();
    json!({
        "namespace":namespace,"family":schedule.family,"version":schedule.version,
        "from":schedule.effective_from,"to":schedule.effective_to,"scope":scope,"rules":rules,
    })
}

pub fn catalog(value: &Value) -> Result<FeeCatalog> {
    let market = &value["market_pack"];
    let broker = &value["broker_contract"];
    Ok(FeeCatalog {
        market_pack: FeePack {
            id: text(&market["id"])?,
            version: text(&market["version"])?,
            families: array(&market["families"])?
                .iter()
                .map(text)
                .collect::<Result<_>>()?,
        },
        broker_contract: BrokerFeeContract {
            id: text(&broker["id"])?,
            version: text(&broker["version"])?,
            broker: text(&broker["broker"])?,
            account: text(&broker["account"])?,
            families: array(&broker["families"])?
                .iter()
                .map(text)
                .collect::<Result<_>>()?,
        },
        schedules: array(&value["schedules"])?
            .iter()
            .map(schedule)
            .collect::<Result<_>>()?,
    })
}

fn schedule(value: &Value) -> Result<FeeSchedule> {
    let scope = &value["scope"];
    let scope = match value["namespace"].as_str() {
        Some("MARKET") => FeeScope::Market(MarketFeeScope {
            market: text(&scope["market"])?,
            venue: text(&scope["venue"])?,
            instrument_class: text(&scope["instrument_class"])?,
            currency: text(&scope["currency"])?,
        }),
        Some("BROKER") => FeeScope::Broker(BrokerFeeScope {
            broker: text(&scope["broker"])?,
            account: text(&scope["account"])?,
            currency: text(&scope["currency"])?,
        }),
        _ => return Err(invalid("MARKET_FEE_NAMESPACE")),
    };
    Ok(FeeSchedule {
        family: text(&value["family"])?,
        version: text(&value["version"])?,
        effective_from: day_index(&value["from"])?,
        effective_to: (!value["to"].is_null())
            .then(|| day_index(&value["to"]))
            .transpose()?,
        scope,
        rules: array(&value["rules"])?
            .iter()
            .map(rule)
            .collect::<Result<_>>()?,
    })
}

fn rule(value: &Value) -> Result<FeeRule> {
    Ok(FeeRule {
        id: text(&value["id"])?,
        family_type: text(&value["type"])?,
        authority: text(&value["authority"])?,
        direction: text(&value["direction"])?,
        scope: text(&value["scope"])?,
        resolution: text(&value["resolution"])?,
        terms: array(&value["terms"])?
            .iter()
            .map(term)
            .collect::<Result<_>>()?,
        minimum: optional_text(&value["minimum"])?,
        maximum: optional_text(&value["maximum"])?,
        quantum: text(&value["quantum"])?,
        rounding: text(&value["rounding"])?,
        pipeline: text(&value["pipeline"])?,
        side: optional_text(&value["side"])?,
        offset: optional_text(&value["offset"])?,
        liquidity: optional_text(&value["liquidity"])?,
    })
}

fn term(value: &Value) -> Result<FeeTerm> {
    let kind = match value["kind"].as_str() {
        Some("FIXED") => FeeTermKind::Fixed,
        Some("RATE") => FeeTermKind::Rate,
        Some("PER_UNIT") => FeeTermKind::PerUnit,
        _ => return Err(invalid("MARKET_FEE_TERM")),
    };
    let basis = match value["basis"].as_str() {
        None if value["basis"].is_null() => None,
        Some("NOTIONAL") => Some(FeeBasisKind::Notional),
        Some("QUANTITY") => Some(FeeBasisKind::Quantity),
        Some("CONTRACTS") => Some(FeeBasisKind::Contracts),
        _ => return Err(invalid("MARKET_FEE_BASIS")),
    };
    Ok(FeeTerm {
        kind,
        basis,
        amount: text(&value["amount"])?,
    })
}

fn array(value: &Value) -> Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid("MARKET_FEE_ARRAY"))
}

fn day_index(value: &Value) -> Result<u64> {
    value.as_u64().ok_or_else(|| invalid("MARKET_FEE_DAY"))
}

fn text(value: &Value) -> Result<String> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid("MARKET_FEE_TEXT"))
}

fn optional_text(value: &Value) -> Result<Option<String>> {
    (!value.is_null()).then(|| text(value)).transpose()
}

fn invalid(code: &str) -> MarketError {
    MarketError {
        kind: ErrorKind::Invalid,
        code: code.into(),
    }
}
