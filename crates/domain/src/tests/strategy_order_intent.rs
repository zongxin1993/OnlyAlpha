use super::*;
use crate::{enums::OnlyCurrencyType, value::OnlyCurrency};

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
