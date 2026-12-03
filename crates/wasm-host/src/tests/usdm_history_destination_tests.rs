use super::rest_authority;

#[test]
fn absolute_history_endpoints_require_a_root_url_with_a_validated_origin() {
    for base in [
        "https://example.com:8443",
        "https://example.com:8443/",
        "HtTpS://example.com:8443/",
    ] {
        assert_eq!(rest_authority(base).unwrap().as_str(), "example.com:8443");
    }
    for base in [
        "http://example.com",
        "https://example.com:8443/prefix/",
        "https://example.com:8443/prefix/with%20space",
        "https://example.com:0/",
        "https://example.com:abc/",
        "https://example.com:+443/",
        "https://example.com:65536/",
        "https://example.com?x",
        "https://example.com/#part",
        "https://example.com/ space",
        "https://user@example.com/prefix",
    ] {
        assert!(rest_authority(base).is_err(), "{base}");
    }
}
