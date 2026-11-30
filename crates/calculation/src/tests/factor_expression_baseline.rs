use std::collections::BTreeMap;

use onlyalpha_operators::algebra::Decimal;

use crate::factor_expr::FactorExpr;

#[test]
fn existing_factor_calls_keep_their_identity_and_dual_mode_semantics() {
    let expr = FactorExpr::compile("SMA($close, 4, 1)").unwrap();
    assert_eq!(expr.canonical(), "SMA($close, 4, 1)");
    // SHA-256 of the canonical two-node DAG record on origin/master 847c7a95.
    assert_eq!(
        expr.fingerprint(),
        "1cb76556634e7529f8677926a34666f14842e0d2f6e2275ce83be440af6a09ad"
    );
    let close = vec![Some(8.into()), Some(0.into()), None, Some(6.into())];
    let vector = expr
        .evaluate_vector(&BTreeMap::from([("close".into(), close.clone())]))
        .unwrap();
    assert_eq!(
        vector,
        [Some(8.into()), Some(6.into()), None, Some(6.into())]
    );
    let row = |value| BTreeMap::from([("close".into(), value)]);
    let mut event = expr.event_executor().unwrap();
    assert_eq!(event.step(&row(close[0].clone())).unwrap(), vector[0]);
    let mut restored = expr.event_executor().unwrap();
    restored.restore_state(event.capture_state()).unwrap();
    for (value, expected) in close.into_iter().zip(vector).skip(1) {
        let input = row(value);
        assert_eq!(event.step(&input).unwrap(), expected);
        assert_eq!(restored.step(&input).unwrap(), expected);
    }
    // A missing sample must preserve the recursive accumulator.
    assert_eq!(restored.step(&row(None)).unwrap(), None);
    assert_eq!(restored.step(&row(Some(2.into()))).unwrap(), Some(5.into()));

    let ema = FactorExpr::compile("EMA($close, 3)").unwrap();
    let close = [10, 14, 10]
        .map(|value| Some(Decimal::from(value)))
        .to_vec();
    assert_eq!(
        ema.evaluate_vector(&BTreeMap::from([("close".into(), close)]))
            .unwrap(),
        [Some(10.into()), Some(12.into()), Some(11.into())],
    );
    for unsupported in [
        "SMA($close, 4)",
        "ROC($close, 1)",
        "MACD($close, 2, 3, 1)",
        "OBV($close, $volume)",
        "BBANDS($close, 2, 2, 3, 0)",
    ] {
        assert!(FactorExpr::compile(unsupported).is_err(), "{unsupported}");
    }
}
