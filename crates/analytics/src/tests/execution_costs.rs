use crate::{
    AnalyticsError, CycleEventKey, EXECUTION_COST_CALCULATION_VERSION, ExecutionCostCompletion,
    ExecutionCostFee, ExecutionCostFill, ExecutionCostMetrics, ExecutionCostMode,
    ExecutionCostOrder, ExecutionCostPrice, ExecutionCostPriceRole, ExecutionCostRequest,
    ExecutionCostScope, ExecutionFillCoverage, Metric, UnavailableReason, analyze_execution_costs,
};
use onlyalpha_domain::{
    enums::{OnlyCurrencyType, OnlyOrderSide},
    numeric::OnlyDecimal,
    value::OnlyCurrency,
};

const DECISION_AT: CycleEventKey = event(10, 2);
const CUTOFF: CycleEventKey = event(30, 2);

const fn event(unix_nanos: i128, sequence: u64) -> CycleEventKey {
    CycleEventKey {
        unix_nanos,
        sequence,
    }
}

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn value(value: &str) -> Metric<OnlyDecimal> {
    Metric::Value(decimal(value))
}

fn currency(code: &str) -> OnlyCurrency {
    OnlyCurrency::new(code, 2, OnlyCurrencyType::Fiat).unwrap()
}

fn scope(side: OnlyOrderSide) -> ExecutionCostScope {
    ExecutionCostScope {
        source_ref: "frozen-run:1".into(),
        decision_id: "decision-1".into(),
        account_id: "account-1".parse().unwrap(),
        cluster_id: Some("cluster-1".parse().unwrap()),
        instrument: "ASSET.VENUE".parse().unwrap(),
        side,
        currency: currency("USD"),
        price_basis: "unaltered-contract-price".into(),
        mode: ExecutionCostMode::Simulated,
    }
}

fn price(
    scope: &ExecutionCostScope,
    anchor: CycleEventKey,
    amount: &str,
    sampling_basis: &str,
    role: ExecutionCostPriceRole,
) -> ExecutionCostPrice {
    ExecutionCostPrice {
        role,
        source_ref: "frozen-market:1".into(),
        instrument: scope.instrument.clone(),
        currency: scope.currency.clone(),
        price_basis: scope.price_basis.clone(),
        sampling_basis: sampling_basis.into(),
        observed_at: anchor,
        visible_at: anchor,
        anchor,
        price: decimal(amount),
    }
}

fn fill(
    scope: &ExecutionCostScope,
    number: u64,
    quantity: &str,
    actual: &str,
    reference: &str,
) -> ExecutionCostFill {
    let at = event(20, number);
    let trade_id = format!("trade-{number}").parse().unwrap();
    let order_id = "order-1".parse().unwrap();
    let fee = ExecutionCostFee {
        scope: scope.clone(),
        application_ref: format!("applied-fee-{number}"),
        order_id,
        trade_id,
        currency: scope.currency.clone(),
        charges: Some(decimal("0")),
        rebates: Some(decimal("0")),
    };
    ExecutionCostFill {
        scope: scope.clone(),
        order_id: fee.order_id.clone(),
        trade_id: fee.trade_id.clone(),
        at,
        quantity: decimal(quantity),
        price: decimal(actual),
        reference_at: Some(at),
        reference: Some(price(
            scope,
            at,
            reference,
            "execution-reference",
            ExecutionCostPriceRole::Slippage(fee.trade_id.clone()),
        )),
        fee: Some(fee),
    }
}

fn partial_fills(scope: &ExecutionCostScope) -> [ExecutionCostFill; 2] {
    let mut first = fill(scope, 1, "4", "101", "100");
    first.fee.as_mut().unwrap().charges = Some(decimal("1.5"));
    let mut second = fill(scope, 2, "2", "102", "101");
    second.fee.as_mut().unwrap().rebates = Some(decimal("0.25"));
    [first, second]
}

fn closed(
    scope: &ExecutionCostScope,
    at: CycleEventKey,
    filled: &str,
    unfilled: &str,
) -> ExecutionCostCompletion {
    ExecutionCostCompletion::OrderClosed {
        scope: scope.clone(),
        at,
        source_ref: "frozen-terminal:1".into(),
        order_id: "order-1".parse().unwrap(),
        filled_quantity: decimal(filled),
        unfilled_quantity: decimal(unfilled),
    }
}

fn request<'a>(
    scope: &ExecutionCostScope,
    fills: &'a [ExecutionCostFill],
) -> ExecutionCostRequest<'a> {
    ExecutionCostRequest {
        scope: scope.clone(),
        target_quantity: decimal("10"),
        multiplier: decimal("1"),
        decision_at: DECISION_AT,
        cutoff: CUTOFF,
        order: Some(ExecutionCostOrder {
            scope: scope.clone(),
            order_id: "order-1".parse().unwrap(),
            quantity: decimal("10"),
        }),
        fills,
        fill_coverage: ExecutionFillCoverage::Verified,
        completion: closed(scope, CUTOFF, "6", "4"),
        decision_price: Some(price(
            scope,
            DECISION_AT,
            "100",
            "decision-mid",
            ExecutionCostPriceRole::Decision,
        )),
        cutoff_price: Some(price(
            scope,
            CUTOFF,
            "103",
            "cutoff-mid",
            ExecutionCostPriceRole::Cutoff,
        )),
    }
}

fn assert_invalid(request: &ExecutionCostRequest<'_>, case: &str) {
    assert!(
        matches!(
            analyze_execution_costs(request),
            Err(AnalyticsError::InvalidInput(_))
        ),
        "expected invalid input for {case}"
    );
}

#[test]
fn partial_buy_uses_fill_weighted_references_and_decision_notional_separately() {
    let scope = scope(OnlyOrderSide::Buy);
    let fills = partial_fills(&scope);
    let request = request(&scope, &fills);
    let report = analyze_execution_costs(&request).unwrap();
    assert_eq!(
        report.metrics,
        ExecutionCostMetrics {
            filled_quantity: value("6"),
            unexecuted_quantity: value("4"),
            slippage_amount: value("6"),
            slippage_bps: value("99.667774086378737542"),
            executed_price_cost: value("8"),
            opportunity_cost: value("12"),
            net_fees: value("1.25"),
            implementation_shortfall: value("21.25"),
            implementation_shortfall_bps: value("212.5"),
        }
    );
    assert_eq!(
        report.calculation_version,
        EXECUTION_COST_CALCULATION_VERSION
    );
    assert_eq!(report.scope, request.scope);
    assert_eq!(report.target_quantity, request.target_quantity);
    assert_eq!(report.multiplier, request.multiplier);
    assert_eq!(report.decision_at, request.decision_at);
    assert_eq!(report.cutoff, request.cutoff);
    assert_eq!(report.order, request.order);
    assert_eq!(report.fill_coverage, request.fill_coverage);
    assert_eq!(report.completion, request.completion);
    assert_eq!(report.decision_price, request.decision_price);
    assert_eq!(report.cutoff_price, request.cutoff_price);
    assert_eq!(report.observed_fill_count, fills.len());
    assert_eq!(report.fill_evidence.len(), fills.len());
    for (evidence, fill) in report.fill_evidence.iter().zip(fills.iter()) {
        assert_eq!(evidence.trade_id, fill.trade_id);
        assert_eq!(evidence.at, fill.at);
        assert_eq!(evidence.reference_at, fill.reference_at);
        assert_eq!(evidence.reference, fill.reference);
        assert_eq!(
            evidence.fee_application_ref.as_deref(),
            Some(fill.fee.as_ref().unwrap().application_ref.as_str())
        );
    }
}

#[test]
fn full_sell_uses_side_multiplier_and_rebates_without_cutoff_price() {
    let mut scope = scope(OnlyOrderSide::Sell);
    scope.mode = ExecutionCostMode::Live;
    for (actual, slip, slip_bps, execution, shortfall, shortfall_bps) in [
        ("103", "-10", "-98.039215686274509804", "-30", "-31", "-310"),
        ("99", "30", "294.117647058823529412", "10", "9", "90"),
    ] {
        let mut fills = [fill(&scope, 1, "5", actual, "102")];
        fills[0].fee.as_mut().unwrap().rebates = Some(decimal("1"));
        let mut request = request(&scope, &fills);
        request.target_quantity = decimal("5");
        request.multiplier = decimal("2");
        request.order.as_mut().unwrap().quantity = decimal("5");
        request.completion = closed(&scope, fills[0].at, "5", "0");
        request.cutoff_price = None;
        let report = analyze_execution_costs(&request).unwrap();
        assert_eq!(report.scope.mode, ExecutionCostMode::Live);
        assert_eq!(report.metrics.filled_quantity, value("5"));
        assert_eq!(report.metrics.unexecuted_quantity, value("0"));
        assert_eq!(report.metrics.slippage_amount, value(slip));
        assert_eq!(report.metrics.slippage_bps, value(slip_bps));
        assert_eq!(report.metrics.executed_price_cost, value(execution));
        assert_eq!(report.metrics.opportunity_cost, value("0"));
        assert_eq!(report.metrics.net_fees, value("-1"));
        assert_eq!(report.metrics.implementation_shortfall, value(shortfall));
        assert_eq!(
            report.metrics.implementation_shortfall_bps,
            value(shortfall_bps)
        );
    }
}

#[test]
fn verified_zero_fills_include_the_opportunity_cost_of_the_whole_decision() {
    let scope = scope(OnlyOrderSide::Buy);
    let mut not_dispatched = request(&scope, &[]);
    not_dispatched.order = None;
    not_dispatched.completion = ExecutionCostCompletion::NeverDispatched {
        scope: scope.clone(),
        at: DECISION_AT,
        source_ref: "frozen-not-dispatched:1".into(),
    };
    let never_dispatched = analyze_execution_costs(&not_dispatched).unwrap();
    assert_eq!(
        never_dispatched.metrics,
        ExecutionCostMetrics {
            filled_quantity: value("0"),
            unexecuted_quantity: value("10"),
            slippage_amount: Metric::Unavailable(UnavailableReason::EmptySample),
            slippage_bps: Metric::Unavailable(UnavailableReason::EmptySample),
            executed_price_cost: value("0"),
            opportunity_cost: value("30"),
            net_fees: value("0"),
            implementation_shortfall: value("30"),
            implementation_shortfall_bps: value("300"),
        }
    );
    let mut cancelled = request(&scope, &[]);
    cancelled.completion = closed(&scope, CUTOFF, "0", "10");
    assert_eq!(
        analyze_execution_costs(&cancelled).unwrap().metrics,
        never_dispatched.metrics
    );

    not_dispatched.decision_price = None;
    let metrics = analyze_execution_costs(&not_dispatched).unwrap().metrics;
    assert_eq!(metrics.executed_price_cost, value("0"));
    assert_eq!(metrics.net_fees, value("0"));
    assert_eq!(
        metrics.opportunity_cost,
        Metric::Unavailable(UnavailableReason::MissingDecisionPrice)
    );
    assert_eq!(
        metrics.implementation_shortfall,
        Metric::Unavailable(UnavailableReason::MissingDecisionPrice)
    );
}

#[test]
fn admitted_resize_preserves_decision_residual_after_the_order_is_filled() {
    let scope = scope(OnlyOrderSide::Buy);
    let fills = partial_fills(&scope);
    let mut request = request(&scope, &fills);
    request.order.as_mut().unwrap().quantity = decimal("6");
    request.completion = closed(&scope, fills[1].at, "6", "0");
    request.cutoff_price.as_mut().unwrap().price = decimal("98");
    let metrics = analyze_execution_costs(&request).unwrap().metrics;
    assert_eq!(metrics.unexecuted_quantity, value("4"));
    assert_eq!(metrics.opportunity_cost, value("-8"));
    assert_eq!(metrics.implementation_shortfall, value("1.25"));
    assert_eq!(metrics.implementation_shortfall_bps, value("12.5"));
}

#[test]
fn unconfirmed_close_preserves_verified_fill_costs_without_final_residual() {
    let scope = scope(OnlyOrderSide::Buy);
    let fills = partial_fills(&scope);
    let mut request = request(&scope, &fills);
    request.completion = ExecutionCostCompletion::Unconfirmed;
    let metrics = analyze_execution_costs(&request).unwrap().metrics;
    let missing = Metric::Unavailable(UnavailableReason::MissingCompletion);
    assert_eq!(metrics.filled_quantity, value("6"));
    assert_eq!(metrics.slippage_amount, value("6"));
    assert_eq!(metrics.slippage_bps, value("99.667774086378737542"));
    assert_eq!(metrics.executed_price_cost, value("8"));
    assert_eq!(metrics.net_fees, value("1.25"));
    assert_eq!(metrics.unexecuted_quantity, missing);
    assert_eq!(metrics.opportunity_cost, missing);
    assert_eq!(metrics.implementation_shortfall, missing);
    assert_eq!(metrics.implementation_shortfall_bps, missing);

    // The second fill already belongs to the decision when terminal evidence arrives.
    request.completion = closed(&scope, fills[1].at, "6", "4");
    let metrics = analyze_execution_costs(&request).unwrap().metrics;
    assert_eq!(metrics.unexecuted_quantity, value("4"));
    assert_eq!(metrics.implementation_shortfall, value("21.25"));
}

#[test]
fn sparse_fills_keep_observations_without_inventing_verified_quantities_or_costs() {
    let scope = scope(OnlyOrderSide::Buy);
    let fills = partial_fills(&scope);
    for submitted in [&fills[..0], &fills[..1], &fills[..]] {
        let mut request = request(&scope, submitted);
        request.fill_coverage = ExecutionFillCoverage::Unverified;
        let report = analyze_execution_costs(&request).unwrap();
        let missing = Metric::Unavailable(UnavailableReason::MissingFillCoverage);
        assert_eq!(report.observed_fill_count, submitted.len());
        assert_eq!(report.fill_evidence.len(), submitted.len());
        assert_eq!(
            report.metrics,
            ExecutionCostMetrics {
                filled_quantity: missing.clone(),
                unexecuted_quantity: missing.clone(),
                slippage_amount: missing.clone(),
                slippage_bps: missing.clone(),
                executed_price_cost: missing.clone(),
                opportunity_cost: missing.clone(),
                net_fees: missing.clone(),
                implementation_shortfall: missing.clone(),
                implementation_shortfall_bps: missing,
            }
        );
    }
}

#[test]
fn missing_execution_reference_does_not_change_implementation_shortfall() {
    let scope = scope(OnlyOrderSide::Buy);
    let mut fills = partial_fills(&scope);
    fills[0].reference = None;
    let metrics = analyze_execution_costs(&request(&scope, &fills))
        .unwrap()
        .metrics;
    let missing = Metric::Unavailable(UnavailableReason::MissingExecutionReference);
    assert_eq!(metrics.slippage_amount, missing);
    assert_eq!(metrics.slippage_bps, missing);
    assert_eq!(metrics.executed_price_cost, value("8"));
    assert_eq!(metrics.opportunity_cost, value("12"));
    assert_eq!(metrics.net_fees, value("1.25"));
    assert_eq!(metrics.implementation_shortfall, value("21.25"));
    assert_eq!(metrics.implementation_shortfall_bps, value("212.5"));
}

#[test]
fn missing_prices_and_fees_withhold_only_dependent_metrics_in_order() {
    let scope = scope(OnlyOrderSide::Buy);
    let mut fills = partial_fills(&scope);
    fills[0].fee.as_mut().unwrap().rebates = None;
    let mut request = request(&scope, &fills);
    request.decision_price = None;
    request.cutoff_price = None;
    let mut metrics = analyze_execution_costs(&request).unwrap().metrics;
    let missing_decision = Metric::Unavailable(UnavailableReason::MissingDecisionPrice);
    let missing_fee = Metric::Unavailable(UnavailableReason::MissingFeeEvidence);
    assert_eq!(metrics.unexecuted_quantity, value("4"));
    assert_eq!(metrics.slippage_amount, value("6"));
    assert_eq!(metrics.executed_price_cost, missing_decision);
    assert_eq!(metrics.opportunity_cost, missing_decision);
    assert_eq!(metrics.net_fees, missing_fee);
    assert_eq!(metrics.implementation_shortfall, missing_decision);
    assert_eq!(metrics.implementation_shortfall_bps, missing_decision);

    request.decision_price = Some(price(
        &scope,
        DECISION_AT,
        "100",
        "decision-mid",
        ExecutionCostPriceRole::Decision,
    ));
    metrics = analyze_execution_costs(&request).unwrap().metrics;
    let missing_cutoff = Metric::Unavailable(UnavailableReason::MissingCutoffPrice);
    assert_eq!(metrics.executed_price_cost, value("8"));
    assert_eq!(metrics.opportunity_cost, missing_cutoff);
    assert_eq!(metrics.implementation_shortfall, missing_cutoff);
    assert_eq!(metrics.implementation_shortfall_bps, missing_cutoff);

    request.cutoff_price = Some(price(
        &scope,
        CUTOFF,
        "103",
        "cutoff-mid",
        ExecutionCostPriceRole::Cutoff,
    ));
    metrics = analyze_execution_costs(&request).unwrap().metrics;
    assert_eq!(metrics.opportunity_cost, value("12"));
    assert_eq!(metrics.implementation_shortfall, missing_fee);
    assert_eq!(metrics.implementation_shortfall_bps, missing_fee);
}

#[test]
fn rejects_inconsistent_order_and_terminal_quantity_evidence() {
    let scope = scope(OnlyOrderSide::Buy);
    let fills = partial_fills(&scope);
    for (completion, case) in [
        (
            closed(&scope, CUTOFF, "6", "3"),
            "terminal does not conserve order quantity",
        ),
        (
            closed(&scope, CUTOFF, "7", "3"),
            "verified fills omit part of terminal quantity",
        ),
        (
            closed(&scope, CUTOFF, "5", "5"),
            "submitted fills exceed terminal quantity",
        ),
        (
            closed(&scope, CUTOFF, "11", "-1"),
            "negative terminal remainder",
        ),
        (
            closed(&scope, event(20, 1), "6", "4"),
            "terminal predates last fill at the same nanosecond",
        ),
        (
            closed(&scope, event(30, 3), "6", "4"),
            "terminal exceeds cutoff at the same nanosecond",
        ),
        (
            ExecutionCostCompletion::NeverDispatched {
                scope: scope.clone(),
                at: CUTOFF,
                source_ref: "frozen-none".into(),
            },
            "never dispatched with an admitted order",
        ),
    ] {
        let mut request = request(&scope, &fills);
        request.completion = completion;
        assert_invalid(&request, case);
    }
    let mut request = request(&scope, &fills);
    request.fill_coverage = ExecutionFillCoverage::Unverified;
    request.completion = closed(&scope, CUTOFF, "5", "5");
    assert_invalid(
        &request,
        "known fills exceed terminal quantity even when coverage is unknown",
    );

    request.completion = ExecutionCostCompletion::Unconfirmed;
    request.order.as_mut().unwrap().quantity = decimal("5");
    assert_invalid(&request, "admitted quantity smaller than known fills");
    request.order.as_mut().unwrap().quantity = decimal("11");
    assert_invalid(&request, "admitted quantity exceeds decision target");

    request.order = None;
    assert_invalid(&request, "fills without an admitted order");
    request.fills = &[];
    request.completion = closed(&scope, CUTOFF, "6", "4");
    assert_invalid(&request, "terminal evidence without the order it refers to");
}

#[test]
fn rejects_repeated_and_mismatched_fill_or_fee_identity_before_missing_evidence() {
    let scope = scope(OnlyOrderSide::Buy);
    for case in [
        "trade identity",
        "fee identity",
        "fill order",
        "fill scope side",
        "fill scope instrument",
        "fill scope currency",
        "fill scope basis",
        "fee order",
        "fee trade",
        "fee currency",
        "negative fee",
        "negative rebate",
        "conflicting reference method",
    ] {
        let mut fills = partial_fills(&scope);
        match case {
            "trade identity" => {
                fills[1].trade_id = fills[0].trade_id.clone();
                fills[1].reference.as_mut().unwrap().role =
                    ExecutionCostPriceRole::Slippage(fills[1].trade_id.clone());
                fills[1].fee = None;
            }
            "fee identity" => {
                let duplicate = fills[0].fee.as_ref().unwrap().application_ref.clone();
                fills[1].fee.as_mut().unwrap().application_ref = duplicate;
            }
            "fill order" => fills[1].order_id = "order-other".parse().unwrap(),
            "fill scope side" => fills[1].scope.side = OnlyOrderSide::Sell,
            "fill scope instrument" => fills[1].scope.instrument = "OTHER.VENUE".parse().unwrap(),
            "fill scope currency" => fills[1].scope.currency = currency("EUR"),
            "fill scope basis" => fills[1].scope.price_basis = "adjusted".into(),
            "fee order" => fills[1].fee.as_mut().unwrap().order_id = "order-other".parse().unwrap(),
            "fee trade" => fills[1].fee.as_mut().unwrap().trade_id = "trade-other".parse().unwrap(),
            "fee currency" => fills[1].fee.as_mut().unwrap().currency = currency("EUR"),
            "negative fee" => fills[1].fee.as_mut().unwrap().charges = Some(decimal("-0.1")),
            "negative rebate" => fills[1].fee.as_mut().unwrap().rebates = Some(decimal("-0.1")),
            "conflicting reference method" => {
                fills[1].reference.as_mut().unwrap().sampling_basis = "another-method".into();
            }
            _ => unreachable!(),
        }
        let mut request = request(&scope, &fills);
        request.fill_coverage = ExecutionFillCoverage::Unverified;
        request.decision_price = None;
        assert_invalid(&request, case);
    }
}

#[test]
fn enforces_event_order_between_decision_fills_and_cutoff() {
    let scope = scope(OnlyOrderSide::Buy);
    let fills = partial_fills(&scope);
    let reversed = [fills[1].clone(), fills[0].clone()];
    assert_invalid(&request(&scope, &reversed), "out-of-order fills");
    let mut repeated_key = fills.clone();
    repeated_key[1].at = repeated_key[0].at;
    repeated_key[1].reference_at = repeated_key[0].reference_at;
    repeated_key[1].reference = None;
    assert_invalid(
        &request(&scope, &repeated_key),
        "repeated fill event key with distinct trade IDs",
    );

    for (at, case) in [
        (DECISION_AT, "fill at decision rather than after it"),
        (event(30, 3), "fill after cutoff at the same nanosecond"),
    ] {
        let mut fills = [fill(&scope, 1, "6", "102", "101")];
        fills[0].at = at;
        fills[0].reference_at = None;
        fills[0].reference = None;
        assert_invalid(&request(&scope, &fills), case);
    }

    let mut fills = [fill(&scope, 1, "6", "102", "101")];
    fills[0].at = CUTOFF;
    let mut request = request(&scope, &fills);
    assert_eq!(
        analyze_execution_costs(&request)
            .unwrap()
            .metrics
            .filled_quantity,
        value("6")
    );
    request.cutoff = DECISION_AT;
    assert_invalid(&request, "empty evaluation window");
}

#[test]
fn rejects_prices_not_visible_to_their_own_role_anchor() {
    let scope = scope(OnlyOrderSide::Buy);
    for case in [
        "decision anchor",
        "decision future visibility",
        "cutoff anchor",
        "cutoff future visibility",
        "reference future anchor",
        "reference future visibility",
        "reference observed after visible",
        "reference currency",
        "reference price basis",
        "cutoff instrument",
    ] {
        let mut fills = partial_fills(&scope);
        let reference = fills[0].reference.as_mut().unwrap();
        match case {
            "reference future anchor" => reference.anchor = event(20, 2),
            "reference future visibility" => reference.visible_at = event(20, 2),
            "reference observed after visible" => reference.visible_at = event(20, 0),
            "reference currency" => reference.currency = currency("EUR"),
            "reference price basis" => reference.price_basis = "adjusted".into(),
            _ => {}
        }
        let mut request = request(&scope, &fills);
        request.fill_coverage = ExecutionFillCoverage::Unverified;
        let decision = request.decision_price.as_mut().unwrap();
        let cutoff = request.cutoff_price.as_mut().unwrap();
        match case {
            "decision anchor" => {
                *decision = price(
                    &scope,
                    event(10, 1),
                    "100",
                    "decision-mid",
                    ExecutionCostPriceRole::Decision,
                )
            }
            "decision future visibility" => decision.visible_at = event(10, 3),
            "cutoff anchor" => {
                *cutoff = price(
                    &scope,
                    event(30, 1),
                    "103",
                    "cutoff-mid",
                    ExecutionCostPriceRole::Cutoff,
                )
            }
            "cutoff future visibility" => cutoff.visible_at = event(30, 3),
            "cutoff instrument" => cutoff.instrument = "OTHER.VENUE".parse().unwrap(),
            _ => {}
        }
        assert_invalid(&request, case);
    }
}

#[test]
fn a_decision_price_can_be_selected_separately_as_a_fill_reference() {
    let scope = scope(OnlyOrderSide::Buy);
    let mut fills = [fill(&scope, 1, "6", "102", "101")];
    let decision = request(&scope, &fills).decision_price.unwrap();
    fills[0].reference_at = Some(DECISION_AT);
    fills[0].reference = Some(decision.clone());
    assert_invalid(
        &request(&scope, &fills),
        "raw decision-price evidence in a fill reference",
    );

    let selected_role = ExecutionCostPriceRole::Slippage(fills[0].trade_id.clone());
    fills[0].reference.as_mut().unwrap().role = selected_role;
    let report = analyze_execution_costs(&request(&scope, &fills)).unwrap();
    assert_eq!(report.decision_price, Some(decision));
    assert_eq!(report.fill_evidence[0].reference, fills[0].reference);
    assert_eq!(report.metrics.slippage_amount, value("12"));
    assert_eq!(report.metrics.executed_price_cost, value("12"));
}

#[test]
fn rejects_slippage_evidence_for_another_fill_or_a_different_anchor() {
    let scope = scope(OnlyOrderSide::Buy);
    let mut fills = partial_fills(&scope);
    // Both fills intentionally evaluate at the same reference time. The price
    // attached to the second fill still needs to name that fill's trade ID.
    fills[1].reference_at = fills[0].reference_at;
    fills[1].reference = fills[0].reference.clone();
    assert_invalid(
        &request(&scope, &fills),
        "slippage evidence for another trade",
    );

    fills[1].reference.as_mut().unwrap().role =
        ExecutionCostPriceRole::Slippage(fills[1].trade_id.clone());
    fills[1].reference_at = Some(event(20, 2));
    assert_invalid(
        &request(&scope, &fills),
        "slippage evidence with a different reference anchor",
    );

    fills[1].reference_at = None;
    assert_invalid(
        &request(&scope, &fills),
        "slippage evidence without the declared reference anchor",
    );

    fills[1].reference = None;
    fills[1].reference_at = Some(event(20, 3));
    assert_invalid(
        &request(&scope, &fills),
        "future reference anchor even without reference price",
    );
}

#[test]
fn rejects_fee_and_completion_evidence_from_another_decision_or_runtime_scope() {
    let scope = scope(OnlyOrderSide::Buy);
    let mut other_run = scope.clone();
    other_run.source_ref = "frozen-run:2".into();
    let mut other_owner = scope.clone();
    other_owner.cluster_id = Some("cluster-2".parse().unwrap());
    let mut other_decision = scope.clone();
    other_decision.decision_id = "decision-2".into();
    for other in [other_run, other_owner, other_decision] {
        let mut fills = partial_fills(&scope);
        fills[1].fee.as_mut().unwrap().scope = other.clone();
        let mut cost = request(&scope, &fills);
        cost.fill_coverage = ExecutionFillCoverage::Unverified;
        assert_invalid(
            &cost,
            "fee evidence scope despite matching order, trade and currency",
        );

        let fills = partial_fills(&scope);
        let mut cost = request(&scope, &fills);
        cost.completion = closed(&other, CUTOFF, "6", "4");
        cost.fill_coverage = ExecutionFillCoverage::Unverified;
        assert_invalid(
            &cost,
            "closed evidence scope despite matching order and quantities",
        );

        let mut cost = request(&scope, &[]);
        cost.order = None;
        cost.completion = ExecutionCostCompletion::NeverDispatched {
            at: DECISION_AT,
            source_ref: "frozen-not-dispatched:1".into(),
            scope: other,
        };
        cost.fill_coverage = ExecutionFillCoverage::Unverified;
        assert_invalid(&cost, "never-dispatched evidence from a different scope");
    }
}

#[test]
fn bounds_number_of_submitted_fills_before_analyzing_the_sample() {
    let scope = scope(OnlyOrderSide::Buy);
    let mut row = fill(&scope, 1, "1", "100", "100");
    row.reference = None;
    row.fee = None;
    let fills = vec![row; 100_001];
    assert!(matches!(
        analyze_execution_costs(&request(&scope, &fills)),
        Err(AnalyticsError::InvalidInput(
            "too many execution cost fills"
        ))
    ));
}

#[test]
fn computes_bps_and_total_cost_from_unrounded_notional_and_price_deltas() {
    let scope = scope(OnlyOrderSide::Buy);
    let precise = "1.0000000000000000005";
    let fills = [fill(&scope, 1, "1", precise, "1")];
    let mut request = request(&scope, &fills);
    request.target_quantity = decimal("2");
    request.order.as_mut().unwrap().quantity = decimal("2");
    request.completion = closed(&scope, CUTOFF, "1", "1");
    request.decision_price.as_mut().unwrap().price = decimal("1");
    request.cutoff_price.as_mut().unwrap().price = decimal(precise);
    let metrics = analyze_execution_costs(&request).unwrap().metrics;
    assert_eq!(metrics.slippage_amount, value("0"));
    assert_eq!(metrics.slippage_bps, value("5e-15"));
    assert_eq!(metrics.executed_price_cost, value("0"));
    assert_eq!(metrics.opportunity_cost, value("0"));
    assert_eq!(metrics.net_fees, value("0"));
    assert_eq!(metrics.implementation_shortfall, value("1e-18"));
    assert_eq!(metrics.implementation_shortfall_bps, value("5e-15"));
}

#[test]
fn keeps_filled_and_unexecuted_quantities_at_their_input_precision() {
    let scope = scope(OnlyOrderSide::Buy);
    let fills = [fill(&scope, 1, "1e-64", "100", "100")];
    let mut request = request(&scope, &fills);
    request.target_quantity = decimal("2e-64");
    request.order.as_mut().unwrap().quantity = decimal("2e-64");
    request.cutoff_price.as_mut().unwrap().price = decimal("100");
    request.completion = closed(&scope, CUTOFF, "1e-64", "1e-64");
    let metrics = analyze_execution_costs(&request).unwrap().metrics;
    assert_eq!(metrics.filled_quantity, value("1e-64"));
    assert_eq!(metrics.unexecuted_quantity, value("1e-64"));
    assert_eq!(metrics.slippage_bps, value("0"));
    assert_eq!(metrics.implementation_shortfall_bps, value("0"));
}

#[test]
fn rejects_invalid_numeric_inputs_and_reports_unpublishable_costs() {
    let scope = scope(OnlyOrderSide::Buy);
    let fills = partial_fills(&scope);
    for invalid in ["0", "-1", "1e28", "1e-65"] {
        let mut request = request(&scope, &fills);
        request.multiplier = decimal(invalid);
        assert_invalid(&request, "multiplier outside positive input range");
        let mut request = self::request(&scope, &fills);
        request.target_quantity = decimal(invalid);
        assert_invalid(&request, "target outside positive input range");
        let mut request = self::request(&scope, &fills);
        request.decision_price.as_mut().unwrap().price = decimal(invalid);
        assert_invalid(&request, "decision price outside positive input range");
        let mut invalid_fill = fills.clone();
        invalid_fill[0].price = decimal(invalid);
        assert_invalid(
            &self::request(&scope, &invalid_fill),
            "fill price outside positive input range",
        );
        invalid_fill = fills.clone();
        invalid_fill[0].quantity = decimal(invalid);
        assert_invalid(
            &self::request(&scope, &invalid_fill),
            "fill quantity outside positive input range",
        );
    }
    let fills = [fill(&scope, 1, "6", "1e16", "1")];
    assert!(matches!(
        analyze_execution_costs(&request(&scope, &fills)),
        Err(AnalyticsError::Numeric(_))
    ));
}
