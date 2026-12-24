//! Reconstruct the original Fee and Domain values at the market-provider boundary.
use super::{Result, checked, config_currency, currency_value, err, id, integer, money, text, wit};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    fee::{
        OnlyFeeAssessment, OnlyOrderFeeEstimate, OnlyOrderFeePolicyBinding, OnlyOrderFundingPlan,
    },
    identifiers::OnlyInstrumentId,
    numeric::OnlyDecimal,
    time::OnlyTimestamp,
    value::OnlyCurrency,
};
use onlyalpha_fee::Catalog;
use onlyalpha_operators::algebra::Decimal;
use serde_json::{Value, json};

/// Retain the validated catalog and its exact scope for independent native
/// evaluation of the guest's order-free quote, bind, estimate and assessment.
pub(super) struct Fees {
    pub catalog: Catalog,
    subject: Value,
}

impl Fees {
    pub fn new(
        catalog: Catalog,
        config: &Value,
        cluster: &str,
        expected_rate: Option<&OnlyDecimal>,
    ) -> Result<Self> {
        let instrument = text(&config["instruments"][0]["id"])?;
        let id: OnlyInstrumentId = checked(instrument.parse())?;
        let venue = id.venue().value();
        let record = catalog.record();
        let schedules = record["schedules"]
            .as_array()
            .ok_or_else(|| err("SPOT_FEE_SCHEDULE"))?;
        let schedule = |namespace: &str| {
            schedules
                .iter()
                .find(|s| s["namespace"] == namespace)
                .filter(|s| s["rules"].as_array().is_some_and(|r| r.len() == 1))
                .ok_or_else(|| err("SPOT_FEE_SCHEDULE"))
        };
        let market = schedule("MARKET")?;
        let broker = schedule("BROKER")?;
        let scope = &market["scope"];
        // 安装时对照显式费率，冷读时从冻结费表恢复，均不采信报价中的费率。
        let rate = match expected_rate {
            Some(rate) => rate.clone(),
            None => checked(text(&market["rules"][0]["terms"][0]["amount"])?.parse())?,
        }
        .to_bounded_plain_string(19, 18)
        .ok_or_else(|| err("SPOT_FEE_RATE"))?;
        if schedules.len() != 2
            || scope["venue"] != venue
            || scope["instrument_class"] != "CASH"
            || scope["currency"] != config["currency"]["code"]
            || record["broker_contract"]["account"] != config["account"]
            || market["rules"][0]["terms"]
                != json!([{"kind":"RATE","basis":"NOTIONAL","amount":rate}])
            || broker["rules"][0]["terms"] != json!([{"kind":"FIXED","amount":"0"}])
        {
            return Err(err("SPOT_FEE_SCHEDULE"));
        }
        let subject = json!({
            "engine":config["engine"],"runtime":config["runtime"],"account":config["account"],
            "broker":record["broker_contract"]["broker"],"gateway":config["gateway"],
            "generation":config["generation"],"runtime_kind":"BACKTEST","cluster":cluster,
            "revision":config["profiles"][cluster]["revision"],"instrument":instrument,"market":scope["market"],
            "venue":venue,"instrument_class":"CASH","currency":config["currency"],
            "side":"BUY","offset":"OPEN",
        });
        Ok(Self { catalog, subject })
    }

    pub fn quote(&self, context: &wit::SimulationContext, basis: Value) -> Result<Value> {
        Ok(checked(self.catalog.quote_one_fill(
            self.subject.clone(),
            context.day_index,
            context.at_ns,
            basis,
            None,
        ))?
        .record())
    }

    pub fn bind(&self, order: &wit::SpotOrder, day: u64) -> Result<onlyalpha_fee::Binding> {
        let mut subject = self.subject.clone();
        subject["side"] = json!(order.side);
        subject["offset"] = json!(order.effect);
        subject["order"] = json!(order.order);
        checked(self.catalog.bind(subject, day))
    }
}

pub(super) fn basis_for(
    price: &wit::Price,
    quantity: &wit::Quantity,
    currency: &str,
) -> Result<(String, Value)> {
    let number = |s: &str| {
        let n = checked(s.parse::<Decimal>())?;
        if s.len() > 128 || n < 0 || n.as_bigint_and_exponent().1.unsigned_abs() > 18 {
            return Err(err("SPOT_FEE_BASIS"));
        }
        Ok(n)
    };
    let quantity = number(&quantity.0)?;
    let exact = number(&price.0)? * &quantity;
    Ok((
        exact.to_plain_string(),
        json!({
            "notional":exact.normalized().to_plain_string(),
            "quantity":quantity.to_plain_string(),"contracts":null,"currency":currency,
        }),
    ))
}

pub(super) fn verify_money(
    value: &wit::Money,
    expected: &Value,
    currency: &wit::Currency,
) -> Result<()> {
    let amount = checked(text(expected)?.parse::<onlyalpha_domain::numeric::OnlyDecimal>())?;
    if &value.unit != currency || super::money_value(value)?.amount() != &amount {
        return Err(err("SPOT_FEE_AMOUNT"));
    }
    Ok(())
}

pub(super) fn verify_totals(fill: &wit::SimulationFill, currency: &wit::Currency) -> Result<()> {
    let mut charges = Decimal::from(0);
    let mut rebates = Decimal::from(0);
    for component in &fill.assessment.components {
        let target = checked(component.target.parse::<Decimal>())?;
        match component.identity.direction.as_str() {
            "CHARGE" => charges += target,
            "REBATE" => rebates += target,
            _ => return Err(err("SPOT_FEE_DIRECTION")),
        }
    }
    verify_money(&fill.charges, &json!(charges.to_string()), currency)?;
    verify_money(&fill.rebates, &json!(rebates.to_string()), currency)
}

pub(super) fn catalog_from_wit(value: &wit::FeeCatalog) -> Result<Catalog> {
    let market = &value.market_pack;
    let broker = &value.broker_contract;
    let schedules: Vec<_> = value.schedules.iter().map(schedule_record).collect();
    let catalog = json!({
        "schema_version":1,
        "market_pack":{"id":market.id,"version":market.version,"families":market.families},
        "broker_contract":{"id":broker.id,"version":broker.version,"broker":broker.broker,
            "account":broker.account,"families":broker.families},
        "schedules":schedules,
    });
    checked(Catalog::new(catalog))
}

fn schedule_record(value: &wit::FeeSchedule) -> Value {
    let (namespace, scope) = match &value.scope {
        wit::FeeScope::Market(scope) => (
            "MARKET",
            json!({
                "market":scope.market,"venue":scope.venue,"instrument_class":scope.instrument_class,
                "currency":scope.currency,
            }),
        ),
        wit::FeeScope::Broker(scope) => (
            "BROKER",
            json!({
                "broker":scope.broker,"account":scope.account,"currency":scope.currency,
            }),
        ),
    };
    let rules: Vec<_> = value
        .rules
        .iter()
        .map(|rule| {
            let terms: Vec<_> = rule
                .terms
                .iter()
                .map(|term| {
                    let kind = match term.kind {
                        wit::FeeTermKind::Fixed => "FIXED",
                        wit::FeeTermKind::Rate => "RATE",
                        wit::FeeTermKind::PerUnit => "PER_UNIT",
                    };
                    let basis = term.basis.map(|basis| match basis {
                        wit::FeeBasisKind::Notional => "NOTIONAL",
                        wit::FeeBasisKind::Quantity => "QUANTITY",
                        wit::FeeBasisKind::Contracts => "CONTRACTS",
                    });
                    let mut record = json!({"kind":kind,"amount":term.amount});
                    if let Some(basis) = basis {
                        record["basis"] = json!(basis);
                    }
                    record
                })
                .collect();
            json!({
                "id":rule.id,"type":rule.family_type,"authority":rule.authority,
                "direction":rule.direction,"scope":rule.scope,"resolution":rule.resolution,
                "terms":terms,"minimum":rule.minimum,"maximum":rule.maximum,"quantum":rule.quantum,
                "rounding":rule.rounding,"pipeline":rule.pipeline,"side":rule.side,
                "offset":rule.offset,"liquidity":rule.liquidity,
            })
        })
        .collect();
    json!({
        "namespace":namespace,"family":value.family,"version":value.version,
        "from":value.effective_from,"to":value.effective_to,"scope":scope,"rules":rules,
    })
}

fn fee_context(value: &wit::FeeContext) -> Result<Value> {
    Ok(json!({
        "engine":value.engine,"runtime":value.runtime,"account":value.account,
        "broker":value.broker,"gateway":value.gateway,"generation":value.generation,
        "runtime_kind":value.runtime_kind,"cluster":value.cluster,"revision":value.revision,
        "instrument":value.instrument,"market":value.market,"venue":value.venue,
        "instrument_class":value.instrument_class,"currency":config_currency(&value.currency)?,
        "side":value.side,"offset":value.offset,
    }))
}

fn basis(value: &wit::FeeBasis) -> Value {
    json!({"notional":value.notional,"quantity":value.quantity,"contracts":value.contracts,"currency":value.currency})
}

fn native_components(values: &[wit::NativeFeeComponent]) -> Vec<Value> {
    values
        .iter()
        .map(|component| {
            let id = &component.identity;
            json!({
                "identity":{"namespace":id.namespace,"authority":id.authority,"family":id.family,
                    "version":id.version,"schedule":id.schedule_fingerprint,"rule":id.rule,
                    "rule_fingerprint":id.rule_fingerprint,"scope":id.calculation_scope,
                    "resolution":id.resolution,"direction":id.direction,"type":id.fee_type},
                "raw":component.raw,"target":component.target,
            })
        })
        .collect()
}

pub(super) fn quote_record(value: &wit::NativeFeeQuote) -> Result<Value> {
    Ok(json!({
        "schema_version":1,"kind":"ANALYTICAL_ESTIMATE","catalog":catalog_from_wit(&value.catalog)?.record(),
        "subject":fee_context(&value.subject)?,"day":value.day_index,"time":value.at_ns,
        "basis":basis(&value.basis),"liquidity":value.liquidity,
        "components":native_components(&value.components),"charges":value.charges,"rebates":value.rebates,
    }))
}

pub(super) fn native_binding_record(value: &wit::FeeBinding) -> Result<Value> {
    let mut subject = fee_context(&value.subject.context)?;
    subject["order"] = json!(value.subject.order);
    Ok(
        json!({"schema_version":1,"catalog":catalog_from_wit(&value.catalog)?.record(),"subject":subject,"day":value.day_index}),
    )
}

pub(super) fn native_assessment_record(value: &wit::NativeFeeAssessment) -> Result<Value> {
    Ok(json!({
        "schema_version":1,"catalog":catalog_from_wit(&value.catalog)?.record(),
        "binding":native_binding_record(&value.binding)?,"day":value.day_index,
        "trade":value.trade,"time":value.at_ns,"fill":basis(&value.fill),
        "cumulative":basis(&value.cumulative),"liquidity":value.liquidity,
        "components":native_components(&value.components),
    }))
}

pub(super) fn native_estimate_record(value: &wit::NativeFeeEstimate) -> Value {
    let totals = |row: &wit::FeeTotals| json!({"charges":row.charges,"rebates":row.rebates});
    json!({
        "schema_version":1,"binding":value.binding_fingerprint,"expected":totals(&value.expected),
        "maximum":totals(&value.maximum),"reservation_charge":value.reservation_charge,
        "assumptions":value.assumptions_fingerprint,
    })
}

fn instrument(value: &str) -> Result<Value> {
    let id: OnlyInstrumentId = checked(value.parse())?;
    Ok(id.to_record())
}

fn subject_record(value: &wit::OrderFeeSubject) -> Result<Value> {
    Ok(json!({
        "schema_version":1,"runtime_id":id(&value.runtime),"account_id":id(&value.account),
        "cluster_id":id(&value.cluster),"order_id":id(&value.order),
        "instrument_id":instrument(&value.instrument)?,
    }))
}

pub(super) fn binding_record(value: &wit::OrderPolicyBinding) -> Result<Value> {
    let mut record = subject_record(&value.subject)?;
    let scope = &value.applicability;
    let contract = &value.broker_contract;
    let fixed: Vec<_> = value
        .fixed
        .iter()
        .map(|row| {
            json!({
                "schema_version":1,"authority":row.authority,"schedule_id":row.identity.id,
                "version":row.identity.version,"fingerprint":row.identity.fingerprint,
            })
        })
        .collect();
    let effective: Vec<_> = value
        .effective
        .iter()
        .map(|row| {
            json!({
                "schema_version":1,"authority":row.authority,"schedule_id":row.schedule,
                "scope_fingerprint":row.scope_fingerprint,
            })
        })
        .collect();
    record["schema_version"] = json!(3);
    record["market_product_id"] = json!(value.product);
    record["market_product_version"] = json!(value.product_version);
    record["market_fee_pack"] = json!({
        "schema_version":1,"pack_id":value.market_pack.id,"pack_version":value.market_pack.version,
        "fingerprint":value.market_pack.fingerprint,
    });
    record["broker_fee_contract"] = json!({
        "schema_version":1,"contract_id":contract.identity.id,"contract_version":contract.identity.version,
        "fingerprint":contract.identity.fingerprint,"broker_id":contract.broker,
        "account_scope":{"schema_version":1,
            "scope_type":if contract.exact_account.is_some() {"EXACT_ACCOUNT"} else {"ALL_ACCOUNTS"},
            "account_id":contract.exact_account.as_deref().map(id)},
    });
    record["applicability_scope"] = json!({
        "schema_version":2,"market_product_id":scope.product,"market":scope.market,"venue":scope.venue,
        "instrument_class":scope.instrument_class,"broker_id":scope.broker,"account_id":id(&scope.account),
        "instrument_id":instrument(&scope.instrument)?,"charge_currency":config_currency(&scope.currency)?,
        "fingerprint":scope.fingerprint,
    });
    record["order_fixed_schedules"] = json!(fixed);
    record["fill_effective_families"] = json!(effective);
    record["charge_currency"] = config_currency(&value.currency)?;
    record["bound_at"] = OnlyTimestamp::from_unix_nanos(value.bound_at_ns.into()).to_record();
    record["fingerprint"] = json!(value.fingerprint);
    Ok(checked(OnlyOrderFeePolicyBinding::from_record(&record))?.to_record())
}

pub(super) fn binding_value(value: &Value) -> Result<wit::OrderPolicyBinding> {
    fn string(value: &Value) -> Result<String> {
        Ok(text(value)?.into())
    }
    fn identifier(value: &Value) -> Result<String> {
        string(&value["value"])
    }
    fn instrument_id(value: &Value) -> Result<String> {
        Ok(checked(OnlyInstrumentId::from_record(value))?.to_string())
    }
    fn currency(value: &Value) -> Result<wit::Currency> {
        Ok(currency_value(&checked(OnlyCurrency::from_record(value))?))
    }
    fn versioned(value: &Value, id: &str, version: &str) -> Result<wit::VersionedIdentity> {
        Ok(wit::VersionedIdentity {
            id: string(&value[id])?,
            version: string(&value[version])?,
            fingerprint: string(&value["fingerprint"])?,
        })
    }
    fn array(value: &Value) -> Result<&[Value]> {
        value
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| err("SPOT_FEE_ARRAY"))
    }
    let contract = &value["broker_fee_contract"];
    let account = &contract["account_scope"]["account_id"];
    let scope = &value["applicability_scope"];
    Ok(wit::OrderPolicyBinding {
        subject: wit::OrderFeeSubject {
            runtime: identifier(&value["runtime_id"])?,
            account: identifier(&value["account_id"])?,
            cluster: identifier(&value["cluster_id"])?,
            order: identifier(&value["order_id"])?,
            instrument: instrument_id(&value["instrument_id"])?,
        },
        product: string(&value["market_product_id"])?,
        product_version: string(&value["market_product_version"])?,
        market_pack: versioned(&value["market_fee_pack"], "pack_id", "pack_version")?,
        broker_contract: wit::BrokerFeeIdentity {
            identity: versioned(contract, "contract_id", "contract_version")?,
            broker: string(&contract["broker_id"])?,
            exact_account: (!account.is_null())
                .then(|| identifier(account))
                .transpose()?,
        },
        applicability: wit::OrderFeeScope {
            product: string(&scope["market_product_id"])?,
            market: string(&scope["market"])?,
            venue: string(&scope["venue"])?,
            instrument_class: string(&scope["instrument_class"])?,
            broker: string(&scope["broker_id"])?,
            account: identifier(&scope["account_id"])?,
            instrument: instrument_id(&scope["instrument_id"])?,
            currency: currency(&scope["charge_currency"])?,
            fingerprint: string(&scope["fingerprint"])?,
        },
        fixed: array(&value["order_fixed_schedules"])?
            .iter()
            .map(|row| {
                Ok(wit::FixedSchedule {
                    authority: string(&row["authority"])?,
                    identity: versioned(row, "schedule_id", "version")?,
                })
            })
            .collect::<Result<_>>()?,
        effective: array(&value["fill_effective_families"])?
            .iter()
            .map(|row| {
                Ok(wit::EffectiveFamily {
                    authority: string(&row["authority"])?,
                    schedule: string(&row["schedule_id"])?,
                    scope_fingerprint: string(&row["scope_fingerprint"])?,
                })
            })
            .collect::<Result<_>>()?,
        currency: currency(&value["charge_currency"])?,
        bound_at_ns: integer(&value["bound_at"]["unix_nanos"])?,
        fingerprint: string(&value["fingerprint"])?,
    })
}

fn target_record(value: &wit::FeeTargetComponent) -> Result<Value> {
    let id = &value.identity;
    Ok(json!({
        "schema_version":1,"identity":{"schema_version":1,"fee_type":id.fee_type,"authority":id.authority,
            "source_id":value.source_id,"schedule_id":id.family,"schedule_version":id.version,
            "schedule_fingerprint":id.schedule_fingerprint,"rule_id":id.rule,"rule_fingerprint":id.rule_fingerprint,
            "calculation_scope":id.calculation_scope,"resolution_policy":id.resolution,"economic_direction":id.direction},
        "raw_amount":money(&value.raw)?,"bounded_amount":money(&value.bounded)?,
        "target_amount":money(&value.target)?,"local_finality":value.finality,
    }))
}

fn assessment_record(value: &wit::OrderFeeAssessment) -> Result<Value> {
    let components = value
        .targets
        .iter()
        .map(target_record)
        .collect::<Result<Vec<_>>>()?;
    let record = json!({
        "schema_version":2,"assessment_id":value.id,"subject":subject_record(&value.subject)?,
        "trade_id":value.trade.as_deref().map(id),"components":components,
        "total_charges":money(&value.total_charges)?,"total_rebates":money(&value.total_rebates)?,
        "policy_fingerprint":value.policy_fingerprint,"resolution_fingerprint":value.resolution_fingerprint,
        "local_finality":value.finality,"binding":binding_record(&value.binding)?,
    });
    Ok(checked(OnlyFeeAssessment::from_record(&record))?.to_record())
}

pub(super) fn estimate_record(value: &wit::OrderFeeEstimate) -> Result<Value> {
    let record = json!({
        "schema_version":2,"expected":assessment_record(&value.expected)?,"maximum":assessment_record(&value.maximum)?,
        "reservation_charge":money(&value.reservation_charge)?,"estimated_rebate":money(&value.estimated_rebate)?,
        "assumptions_fingerprint":value.assumptions_fingerprint,
    });
    Ok(checked(OnlyOrderFeeEstimate::from_record(&record))?.to_record())
}

pub(super) fn funding_record(value: &wit::FundingPlan) -> Result<Value> {
    let record = json!({
        "schema_version":1,"order_id":id(&value.order),
        "principal_reservation":money(&value.principal_reserve)?,"fee_reservation":money(&value.fee_reserve)?,
        "total_reservation":money(&value.total_reserve)?,"binding_fingerprint":value.binding_fingerprint,
        "estimate_fingerprint":value.estimate_fingerprint,
    });
    Ok(checked(OnlyOrderFundingPlan::from_record(&record))?.to_record())
}
