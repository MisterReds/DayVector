use axum::http::HeaderMap;

/// Parse the explicit opt-in. The storage/read increment does not advertise
/// full hierarchy-v1 support; write and replica cursor behavior is unchanged.
pub(super) fn requests_hierarchy_v1(headers: &HeaderMap) -> bool {
    contains(headers, "hierarchy-v1")
}

pub(super) fn contains(headers: &HeaderMap, expected: &str) -> bool {
    headers
        .get_all("dayvector-capabilities")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|token| token.trim_matches([' ', '\t']) == expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn no_header_or_unknown_tokens_preserve_legacy() {
        let mut h = HeaderMap::new();
        assert!(!requests_hierarchy_v1(&h));
        h.insert(
            "dayvector-capabilities",
            HeaderValue::from_static("hierarchy-v10, xhierarchy-v1, HIERARCHY-V1"),
        );
        assert!(!requests_hierarchy_v1(&h));
    }

    #[test]
    fn exact_opt_in_among_repeated_and_comma_separated_values() {
        let mut h = HeaderMap::new();
        h.append("dayvector-capabilities", HeaderValue::from_static("other-v2"));
        h.append(
            "dayvector-capabilities",
            HeaderValue::from_static("other-v3,\t hierarchy-v1 , other-v4"),
        );
        assert!(requests_hierarchy_v1(&h));
    }

    #[test]
    fn invalid_header_bytes_do_not_opt_in() {
        let mut h = HeaderMap::new();
        h.insert(
            "dayvector-capabilities",
            HeaderValue::from_bytes(b"hierarchy-v1,\xff").unwrap(),
        );
        assert!(!requests_hierarchy_v1(&h));
    }
}
