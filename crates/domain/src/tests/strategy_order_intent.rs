use super::*;
use crate::{
    enums::OnlyCurrencyType,
    trading::{
        OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint, OnlyPositionEffect,
        OnlyPositionMode, OnlyPositionSide,
    },
    value::OnlyCurrency,
};

fn usdt(amount: &str) -> OnlyMoney {
    OnlyMoney::new(
        amount.parse().unwrap(),
        OnlyCurrency::new("USDT", 2, OnlyCurrencyType::Crypto).unwrap(),
    )
    .unwrap()
}

#[test]
fn base_and_quote_order_intents_retain_their_original_amount_units() {
    let instrument: OnlyInstrumentId = "BTCUSDT.X".parse().unwrap();
    let quantity: OnlyDecimal = "0.125".parse().unwrap();
    let limit: OnlyDecimal = "125.00".parse().unwrap();
    let base = OrderIntent::new(
        instrument.clone(),
        OnlyOrderSide::Sell,
        OnlyOrderType::Limit,
        quantity.clone(),
        Some(limit.clone()),
        OnlyTimeInForce::Gtc,
        "exit",
    )
    .unwrap();
    assert_eq!(
        base.amount(),
        &OrderIntentAmount::BaseQuantity(quantity.clone())
    );
    assert_eq!(base.quantity(), Some(&quantity));
    assert_eq!(base.quote_budget(), None);
    assert_eq!(base.side(), OnlyOrderSide::Sell);
    assert_eq!(base.limit_price(), Some(&limit));

    let budget = usdt("100.01");
    let quote = OrderIntent::quote_market_buy(
        instrument.clone(),
        budget.clone(),
        OnlyTimeInForce::Day,
        "entry",
    )
    .unwrap();
    assert_eq!(
        quote.amount(),
        &OrderIntentAmount::QuoteBudget(budget.clone())
    );
    assert_eq!(quote.instrument(), &instrument);
    assert_eq!(quote.quote_budget(), Some(&budget));
    assert_eq!(quote.quantity(), None);
    assert_eq!(quote.side(), OnlyOrderSide::Buy);
    assert_eq!(quote.order_type(), OnlyOrderType::Market);
    assert_eq!(quote.time_in_force(), OnlyTimeInForce::Day);
    assert_eq!(quote.limit_price(), None);
    assert_eq!(quote.reason_code(), "entry");
}

#[test]
fn quote_intents_reject_nonpositive_budgets_and_empty_reasons() {
    let instrument: OnlyInstrumentId = "BTCUSDT.X".parse().unwrap();
    for amount in ["0.00", "-0.01"] {
        assert!(
            OrderIntent::quote_market_buy(
                instrument.clone(),
                usdt(amount),
                OnlyTimeInForce::Day,
                "buy"
            )
            .is_err()
        );
    }
    assert!(
        OrderIntent::quote_market_buy(instrument, usdt("0.01"), OnlyTimeInForce::Day, " ").is_err()
    );
}

#[test]
fn contract_limit_intents_keep_the_four_explicit_directions() {
    use OnlyExecutionIntent as Execution;
    use OnlyExposureConstraint::{None as Unrestricted, ReduceOnly};
    use OnlyOrderSide::{Buy, Sell};
    use OnlyPositionEffect::{Close, Open};
    use OnlyPositionSide::{Long, Short};

    let instrument: OnlyInstrumentId = "BTCUSDT.X".parse().unwrap();
    let quantity: OnlyDecimal = "2.5".parse().unwrap();
    let limit: OnlyDecimal = "100.00".parse().unwrap();
    for (side, position, effect, constraint) in [
        (Buy, Long, Open, Unrestricted),
        (Sell, Short, Open, Unrestricted),
        (Sell, Long, Close, ReduceOnly),
        (Buy, Short, Close, ReduceOnly),
    ] {
        let execution = Execution::new(
            side,
            position,
            effect,
            OnlyCloseScope::Any,
            constraint,
            OnlyPositionMode::Netting,
        )
        .unwrap();
        let intent = OrderIntent::contract_limit(
            instrument.clone(),
            execution.clone(),
            quantity.clone(),
            limit.clone(),
            OnlyTimeInForce::Gtc,
            "rebalance",
        )
        .unwrap();
        assert_eq!(intent.contract_quantity(), Some(&quantity));
        assert_eq!(intent.execution_intent(), Some(&execution));
        assert_eq!(intent.quantity(), None);
        assert_eq!(intent.quote_budget(), None);
        assert_eq!(intent.side(), side);
        assert_eq!(intent.order_type(), OnlyOrderType::Limit);
        assert_eq!(intent.limit_price(), Some(&limit));
    }
}

#[test]
fn contract_limit_intents_reject_invalid_requests() {
    for (side, effect, constraint) in [
        (
            OnlyOrderSide::Buy,
            OnlyPositionEffect::Open,
            OnlyExposureConstraint::ReduceOnly,
        ),
        (
            OnlyOrderSide::Buy,
            OnlyPositionEffect::Close,
            OnlyExposureConstraint::None,
        ),
    ] {
        assert!(
            OnlyExecutionIntent::new(
                side,
                OnlyPositionSide::Long,
                effect,
                OnlyCloseScope::Any,
                constraint,
                OnlyPositionMode::Netting,
            )
            .is_err()
        );
    }
    let execution = OnlyExecutionIntent::new(
        OnlyOrderSide::Buy,
        OnlyPositionSide::Long,
        OnlyPositionEffect::Open,
        OnlyCloseScope::Any,
        OnlyExposureConstraint::None,
        OnlyPositionMode::Netting,
    )
    .unwrap();
    for (quantity, limit, reason) in [
        ("0", "100", "entry"),
        ("-1", "100", "entry"),
        ("1", "0", "entry"),
        ("1", "-1", "entry"),
        ("1", "100", " "),
    ] {
        assert!(
            OrderIntent::contract_limit(
                "BTCUSDT.X".parse().unwrap(),
                execution.clone(),
                quantity.parse().unwrap(),
                limit.parse().unwrap(),
                OnlyTimeInForce::Gtc,
                reason,
            )
            .is_err()
        );
    }
}

#[test]
fn readonly_positions_distinguish_side_from_absolute_quantity() {
    let instrument: OnlyInstrumentId = "BTCUSDT.X".parse().unwrap();
    let one: OnlyDecimal = "1".parse().unwrap();
    let zero: OnlyDecimal = "0".parse().unwrap();
    let long = ReadonlyPosition::new(instrument.clone(), one.clone(), None).unwrap();
    let short = ReadonlyPosition::with_side(
        instrument.clone(),
        OnlyPositionSide::Short,
        one.clone(),
        None,
    )
    .unwrap();
    assert_eq!(long.side(), OnlyPositionSide::Long);
    assert_eq!(short.side(), OnlyPositionSide::Short);
    assert_eq!(long.quantity(), short.quantity());
    assert_eq!(
        ReadonlyPosition::new(instrument.clone(), zero.clone(), None)
            .unwrap()
            .side(),
        OnlyPositionSide::Flat
    );
    for (side, quantity) in [
        (OnlyPositionSide::Short, zero),
        (OnlyPositionSide::Flat, one),
        (OnlyPositionSide::Short, "-1".parse().unwrap()),
    ] {
        assert!(ReadonlyPosition::with_side(instrument.clone(), side, quantity, None).is_err());
    }
}
