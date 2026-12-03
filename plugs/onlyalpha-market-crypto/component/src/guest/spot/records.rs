//! Lossless projections of the existing Fee, Domain and Spot model records.
use super::*;
use onlyalpha_domain::{fee::OnlyOrderFeePolicyBinding, identifiers::OnlyInstrumentId};

pub(super) fn text(value: &Value) -> Result<String> {
    value.as_str().map(str::to_owned).ok_or_else(record_error)
}

fn optional_text(value: &Value) -> Result<Option<String>> {
    (!value.is_null()).then(|| text(value)).transpose()
}

fn array(value: &Value) -> Result<&[Value]> {
    value.as_array().map(Vec::as_slice).ok_or_else(record_error)
}

fn integer(value: &Value) -> Result<u64> {
    value.as_u64().ok_or_else(record_error)
}

fn days(value: &Value) -> Result<u16> {
    u16::try_from(integer(value)?).map_err(|_| record_error())
}

fn record_error() -> MarketError {
    invalid("SPOT_MODEL_RECORD")
}

pub(super) fn currency(value: &OnlyCurrency) -> Currency {
    Currency {
        code: value.code().into(),
        precision: value.precision(),
        kind: value.currency_type().as_str().into(),
    }
}

pub(super) fn currency_record(value: &Value) -> Result<Currency> {
    let native = OnlyCurrency::from_record(value).map_err(|_| record_error())?;
    Ok(currency(&native))
}

pub(super) fn money(value: &OnlyMoney) -> Money {
    Money {
        value: value.amount().to_string(),
        unit: currency(value.currency()),
    }
}

pub(super) fn money_record(value: &Value) -> Result<Money> {
    let native = OnlyMoney::from_record(value).map_err(|_| record_error())?;
    Ok(money(&native))
}

pub(super) fn settlement(value: &Value) -> Result<SettlementPolicy> {
    Ok(SettlementPolicy {
        id: text(&value["id"])?,
        version: text(&value["version"])?,
        asset_booked: days(&value["asset_booked"])?,
        asset_trade_available: days(&value["asset_trade_available"])?,
        cash_booked: days(&value["cash_booked"])?,
        cash_trade_available: days(&value["cash_trade_available"])?,
        cash_withdrawable: days(&value["cash_withdrawable"])?,
        legal_settled: days(&value["legal_settled"])?,
    })
}

fn fee_context(value: &Value) -> Result<FeeContext> {
    Ok(FeeContext {
        engine: text(&value["engine"])?,
        runtime: text(&value["runtime"])?,
        account: text(&value["account"])?,
        broker: text(&value["broker"])?,
        gateway: text(&value["gateway"])?,
        generation: text(&value["generation"])?,
        runtime_kind: text(&value["runtime_kind"])?,
        cluster: text(&value["cluster"])?,
        revision: text(&value["revision"])?,
        instrument: text(&value["instrument"])?,
        market: text(&value["market"])?,
        venue: text(&value["venue"])?,
        instrument_class: text(&value["instrument_class"])?,
        currency: currency_record(&value["currency"])?,
        side: text(&value["side"])?,
        offset: text(&value["offset"])?,
    })
}

fn fee_binding(value: &Value) -> Result<FeeBinding> {
    let subject = &value["subject"];
    Ok(FeeBinding {
        catalog: catalog(&value["catalog"])?,
        subject: FeeSubject {
            context: fee_context(subject)?,
            order: text(&subject["order"])?,
        },
        day_index: integer(&value["day"])?,
    })
}

fn basis(value: &Value) -> Result<FeeBasis> {
    Ok(FeeBasis {
        notional: text(&value["notional"])?,
        quantity: text(&value["quantity"])?,
        contracts: optional_text(&value["contracts"])?,
        currency: text(&value["currency"])?,
    })
}

fn native_component(value: &Value) -> Result<NativeFeeComponent> {
    let id = &value["identity"];
    Ok(NativeFeeComponent {
        identity: FeeIdentity {
            namespace: text(&id["namespace"])?,
            authority: text(&id["authority"])?,
            family: text(&id["family"])?,
            version: text(&id["version"])?,
            schedule_fingerprint: text(&id["schedule"])?,
            rule: text(&id["rule"])?,
            rule_fingerprint: text(&id["rule_fingerprint"])?,
            calculation_scope: text(&id["scope"])?,
            resolution: text(&id["resolution"])?,
            direction: text(&id["direction"])?,
            fee_type: text(&id["type"])?,
        },
        raw: text(&value["raw"])?,
        target: text(&value["target"])?,
    })
}

pub(super) fn native_assessment(value: &Value) -> Result<NativeFeeAssessment> {
    Ok(NativeFeeAssessment {
        catalog: catalog(&value["catalog"])?,
        binding: fee_binding(&value["binding"])?,
        day_index: integer(&value["day"])?,
        trade: text(&value["trade"])?,
        at_ns: integer(&value["time"])?,
        fill: basis(&value["fill"])?,
        cumulative: basis(&value["cumulative"])?,
        liquidity: optional_text(&value["liquidity"])?,
        components: array(&value["components"])?
            .iter()
            .map(native_component)
            .collect::<Result<_>>()?,
    })
}

pub(super) fn quote(
    value: &Value,
    execution_price: Price,
    size: Quantity,
    context: SimulationContext,
) -> Result<SimulationQuote> {
    let quote = &value["fee_quote"];
    Ok(SimulationQuote {
        quote: NativeFeeQuote {
            catalog: catalog(&quote["catalog"])?,
            subject: fee_context(&quote["subject"])?,
            day_index: integer(&quote["day"])?,
            at_ns: integer(&quote["time"])?,
            basis: basis(&quote["basis"])?,
            liquidity: optional_text(&quote["liquidity"])?,
            components: array(&quote["components"])?
                .iter()
                .map(native_component)
                .collect::<Result<_>>()?,
            charges: text(&quote["charges"])?,
            rebates: text(&quote["rebates"])?,
        },
        charges: money_record(&value["charges"])?,
        rebates: money_record(&value["rebates"])?,
        notional: money_record(&value["gross_notional"])?,
        fee_quote_fingerprint: text(&value["fee_quote_fingerprint"])?,
        policy_fingerprint: text(&value["policy_fingerprint"])?,
        rules_fingerprint: text(&value["rules_fingerprint"])?,
        execution_price,
        size,
        context,
    })
}

fn totals(value: &Value) -> Result<FeeTotals> {
    Ok(FeeTotals {
        charges: text(&value["charges"])?,
        rebates: text(&value["rebates"])?,
    })
}

fn native_estimate(value: &Value) -> Result<NativeFeeEstimate> {
    Ok(NativeFeeEstimate {
        binding_fingerprint: text(&value["binding"])?,
        expected: totals(&value["expected"])?,
        maximum: totals(&value["maximum"])?,
        reservation_charge: text(&value["reservation_charge"])?,
        assumptions_fingerprint: text(&value["assumptions"])?,
    })
}

fn identifier(value: &Value) -> Result<String> {
    text(&value["value"])
}

fn instrument(value: &Value) -> Result<String> {
    let id = OnlyInstrumentId::from_record(value).map_err(|_| record_error())?;
    Ok(id.to_string())
}

fn subject(value: &Value) -> Result<OrderFeeSubject> {
    Ok(OrderFeeSubject {
        runtime: identifier(&value["runtime_id"])?,
        account: identifier(&value["account_id"])?,
        cluster: identifier(&value["cluster_id"])?,
        order: identifier(&value["order_id"])?,
        instrument: instrument(&value["instrument_id"])?,
    })
}

fn versioned(value: &Value, id: &str, version: &str) -> Result<VersionedIdentity> {
    Ok(VersionedIdentity {
        id: text(&value[id])?,
        version: text(&value[version])?,
        fingerprint: text(&value["fingerprint"])?,
    })
}

fn domain_binding(value: &Value) -> Result<OrderPolicyBinding> {
    let contract = &value["broker_fee_contract"];
    let scope = &value["applicability_scope"];
    let exact_account = &contract["account_scope"]["account_id"];
    Ok(OrderPolicyBinding {
        subject: subject(value)?,
        product: text(&value["market_product_id"])?,
        product_version: text(&value["market_product_version"])?,
        market_pack: versioned(&value["market_fee_pack"], "pack_id", "pack_version")?,
        broker_contract: BrokerFeeIdentity {
            identity: versioned(contract, "contract_id", "contract_version")?,
            broker: text(&contract["broker_id"])?,
            exact_account: (!exact_account.is_null())
                .then(|| identifier(exact_account))
                .transpose()?,
        },
        applicability: OrderFeeScope {
            product: text(&scope["market_product_id"])?,
            market: text(&scope["market"])?,
            venue: text(&scope["venue"])?,
            instrument_class: text(&scope["instrument_class"])?,
            broker: text(&scope["broker_id"])?,
            account: identifier(&scope["account_id"])?,
            instrument: instrument(&scope["instrument_id"])?,
            currency: currency_record(&scope["charge_currency"])?,
            fingerprint: text(&scope["fingerprint"])?,
        },
        fixed: array(&value["order_fixed_schedules"])?
            .iter()
            .map(|row| {
                Ok(FixedSchedule {
                    authority: text(&row["authority"])?,
                    identity: versioned(row, "schedule_id", "version")?,
                })
            })
            .collect::<Result<_>>()?,
        effective: array(&value["fill_effective_families"])?
            .iter()
            .map(|row| {
                Ok(EffectiveFamily {
                    authority: text(&row["authority"])?,
                    schedule: text(&row["schedule_id"])?,
                    scope_fingerprint: text(&row["scope_fingerprint"])?,
                })
            })
            .collect::<Result<_>>()?,
        currency: currency_record(&value["charge_currency"])?,
        bound_at_ns: integer(&value["bound_at"]["unix_nanos"])?,
        fingerprint: text(&value["fingerprint"])?,
    })
}

pub(super) fn read_binding(value: OrderPolicyBinding) -> Result<OnlyOrderFeePolicyBinding> {
    let conflict = || error(ErrorKind::Conflict, "SPOT_SIMULATION_FEE_BINDING_CONFLICT");
    if value.fixed.len() != 2 || !value.effective.is_empty() {
        return Err(conflict());
    }
    let id = |value: &str| json!({"schema_version":1,"value":value});
    let instrument_record = |value: &str| -> Result<Value> {
        let instrument: OnlyInstrumentId = canonical(value, "SPOT_MODEL_INSTRUMENT")?;
        Ok(instrument.to_record())
    };
    let contract = &value.broker_contract;
    let scope = &value.applicability;
    let exact_account = contract.exact_account.as_deref().map(id);
    let fixed: Vec<_> = value
        .fixed
        .iter()
        .map(|row| {
            json!({"schema_version":1,"authority":row.authority,"schedule_id":row.identity.id,
            "version":row.identity.version,"fingerprint":row.identity.fingerprint})
        })
        .collect();
    let record = json!({
        "schema_version":3,
        "runtime_id":id(&value.subject.runtime),
        "account_id":id(&value.subject.account),
        "cluster_id":id(&value.subject.cluster),
        "order_id":id(&value.subject.order),
        "instrument_id":instrument_record(&value.subject.instrument)?,
        "market_product_id":value.product,
        "market_product_version":value.product_version,
        "market_fee_pack":{"schema_version":1,"pack_id":value.market_pack.id,
            "pack_version":value.market_pack.version,"fingerprint":value.market_pack.fingerprint},
        "broker_fee_contract":{"schema_version":1,"contract_id":contract.identity.id,
            "contract_version":contract.identity.version,"fingerprint":contract.identity.fingerprint,
            "broker_id":contract.broker,"account_scope":{"schema_version":1,
                "scope_type":if exact_account.is_some(){"EXACT_ACCOUNT"}else{"ALL_ACCOUNTS"},
                "account_id":exact_account}},
        "applicability_scope":{"schema_version":2,"market_product_id":scope.product,
            "market":scope.market,"venue":scope.venue,"instrument_class":scope.instrument_class,
            "broker_id":scope.broker,"account_id":id(&scope.account),
            "instrument_id":instrument_record(&scope.instrument)?,
            "charge_currency":super::currency(&scope.currency)?.to_record(),"fingerprint":scope.fingerprint},
        "order_fixed_schedules":fixed,
        "fill_effective_families":[],
        "charge_currency":super::currency(&value.currency)?.to_record(),
        "bound_at":OnlyTimestamp::from_unix_nanos(value.bound_at_ns.into()).to_record(),
        "fingerprint":value.fingerprint,
    });
    let binding = OnlyOrderFeePolicyBinding::from_record(&record).map_err(|_| conflict())?;
    if binding.to_record() != record {
        return Err(conflict());
    }
    Ok(binding)
}

fn target_component(value: &Value, binding: &OrderPolicyBinding) -> Result<FeeTargetComponent> {
    let id = &value["identity"];
    let source_id = text(&id["source_id"])?;
    let namespace = if source_id == binding.market_pack.id {
        "MARKET"
    } else if source_id == binding.broker_contract.identity.id {
        "BROKER"
    } else {
        return Err(record_error());
    };
    Ok(FeeTargetComponent {
        identity: FeeIdentity {
            namespace: namespace.into(),
            authority: text(&id["authority"])?,
            family: text(&id["schedule_id"])?,
            version: text(&id["schedule_version"])?,
            schedule_fingerprint: text(&id["schedule_fingerprint"])?,
            rule: text(&id["rule_id"])?,
            rule_fingerprint: text(&id["rule_fingerprint"])?,
            calculation_scope: text(&id["calculation_scope"])?,
            resolution: text(&id["resolution_policy"])?,
            direction: text(&id["economic_direction"])?,
            fee_type: text(&id["fee_type"])?,
        },
        source_id,
        raw: money_record(&value["raw_amount"])?,
        bounded: money_record(&value["bounded_amount"])?,
        target: money_record(&value["target_amount"])?,
        finality: text(&value["local_finality"])?,
    })
}

fn assessment(value: &Value) -> Result<OrderFeeAssessment> {
    let binding = domain_binding(&value["binding"])?;
    let trade = &value["trade_id"];
    Ok(OrderFeeAssessment {
        id: text(&value["assessment_id"])?,
        subject: subject(&value["subject"])?,
        trade: (!trade.is_null()).then(|| identifier(trade)).transpose()?,
        targets: array(&value["components"])?
            .iter()
            .map(|row| target_component(row, &binding))
            .collect::<Result<_>>()?,
        total_charges: money_record(&value["total_charges"])?,
        total_rebates: money_record(&value["total_rebates"])?,
        policy_fingerprint: text(&value["policy_fingerprint"])?,
        resolution_fingerprint: text(&value["resolution_fingerprint"])?,
        finality: text(&value["local_finality"])?,
        binding,
    })
}

fn estimate(value: &Value) -> Result<OrderFeeEstimate> {
    Ok(OrderFeeEstimate {
        expected: assessment(&value["expected"])?,
        maximum: assessment(&value["maximum"])?,
        reservation_charge: money_record(&value["reservation_charge"])?,
        estimated_rebate: money_record(&value["estimated_rebate"])?,
        assumptions_fingerprint: text(&value["assumptions_fingerprint"])?,
    })
}

fn funding(value: &Value) -> Result<FundingPlan> {
    Ok(FundingPlan {
        order: identifier(&value["order_id"])?,
        principal_reserve: money_record(&value["principal_reservation"])?,
        fee_reserve: money_record(&value["fee_reservation"])?,
        total_reserve: money_record(&value["total_reservation"])?,
        binding_fingerprint: text(&value["binding_fingerprint"])?,
        estimate_fingerprint: text(&value["estimate_fingerprint"])?,
    })
}

pub(super) fn admission(value: &Value, rules_fingerprint: &str) -> Result<SimulationAdmission> {
    let evidence = &value["market_provenance"];
    let reference =
        OnlyPrice::from_record(&evidence["reference_price"]).map_err(|_| record_error())?;
    let provenance = SimulationProvenance {
        rules_fingerprint: rules_fingerprint.into(),
        reference: price_value(&reference),
        exact_notional: text(&evidence["exact_notional"])?,
        at_ns: integer(&evidence["time"])?,
        cause: text(&evidence["cause"])?,
    };
    match value["accepted"].as_bool() {
        Some(false) => Ok(SimulationAdmission::Rejected(SimulationRejected {
            code: text(&value["reason"])?,
            provenance,
        })),
        Some(true) => {
            let contract = &value["contract"];
            Ok(SimulationAdmission::Accepted(SimulationAccepted {
                binding: domain_binding(&contract["binding"])?,
                estimate: estimate(&contract["estimate"])?,
                funding: funding(&contract["funding"])?,
                fee_budget: text(&value["fee_budget"])?,
                gross_notional: money_record(&value["notional"])?,
                settlement: settlement(&value["settlement_policy"])?,
                provenance,
                native_binding: fee_binding(&value["native_fee_binding"])?,
                native_estimate: native_estimate(&value["native_fee_estimate"])?,
            }))
        }
        None => Err(record_error()),
    }
}
