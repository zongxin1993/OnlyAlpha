use super::*;

#[test]
fn backtest_reference_documents_match_the_frozen_binance_responses() {
    let raw: [&[u8]; 4] = [
        include_bytes!("../../../../test-data/crypto-backtest/usdm-reference-exchange.json"),
        include_bytes!("../../tests/fixtures/usdm-funding.json"),
        include_bytes!("../../tests/fixtures/usdm-brackets.json"),
        include_bytes!("../../tests/fixtures/usdm-account.json"),
    ];
    let capture = ReferenceCapture::usdm(
        raw,
        "2026-08-31T00:00:00Z".parse().unwrap(),
        "2026-08-01T00:00:00Z".parse().unwrap(),
        Some("2026-09-02T00:00:00Z".parse().unwrap()),
    )
    .unwrap();
    let documents: [(&str, &[u8]); 2] = [
        (
            "BINANCE_USDM_PUBLIC",
            include_bytes!("../../../../test-data/crypto-backtest/usdm-reference-public.json"),
        ),
        (
            "BINANCE_USDM",
            include_bytes!("../../../../test-data/crypto-backtest/usdm-reference-account.json"),
        ),
    ];
    assert_eq!(capture.raw_evidence(), raw);
    assert_eq!(capture.authorities().len(), documents.len());
    for (authority, (id, expected)) in capture.authorities().iter().zip(documents) {
        let (actual_id, actual) = resource_document(authority).unwrap();
        assert_eq!(actual_id, id);
        assert_eq!(actual.as_slice(), expected, "{id}");
    }
}
