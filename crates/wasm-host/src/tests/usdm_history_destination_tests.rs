use super::rest_authority;

#[test]
fn absolute_history_endpoints_keep_the_validated_origin_of_a_prefixed_base() {
    for base in [
        "https://example.com:8443",
        "https://example.com:8443/prefix/",
        "https://example.com:8443/prefix/with%20space",
    ] {
        assert_eq!(rest_authority(base).unwrap().as_str(), "example.com:8443");
    }
    for base in [
        "http://example.com",
        "https://example.com:0/base",
        "https://example.com:abc/base",
        "https://example.com?x",
        "https://example.com/#part",
        "https://example.com/ space",
        "https://user@example.com/prefix",
    ] {
        assert!(rest_authority(base).is_err(), "{base}");
    }
}
