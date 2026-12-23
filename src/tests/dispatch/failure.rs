//! The published list of failure codes.

use crate::tests::support::lf;

#[test]
fn asset_dispatch_failure_codes_cover_worker() {
    let checkout = include_str!("../../asset_dispatch.rs");
    let known = crate::asset_dispatch::FAILURE_CODES;
    let unique: std::collections::HashSet<_> = known.iter().collect();
    assert_eq!(unique.len(), known.len());
    assert!(!known.contains(&"other"));
    // Windows checkouts are CRLF: check both line endings whatever this checkout uses.
    let crlf = lf(checkout).replace('\n', "\r\n");
    for source in [checkout, crlf.as_str()] {
        let source = &lf(source);
        let mut used = std::collections::HashSet::new();
        let compact: String = source.split_whitespace().collect();
        for literal in compact.split("self.fail(&key,&entry,\"").skip(1) {
            used.insert(literal.split('"').next().unwrap());
        }
        let start = source.find("fn rejected_submission").unwrap();
        let end = start + source[start..].find("\n}\n").unwrap();
        for literal in source[start..end].split("Some(\"").skip(1) {
            used.insert(literal.split('"').next().unwrap());
        }
        // Every persisted literal is known, and no known code is stale.
        assert_eq!(used, known.iter().copied().collect());
    }
}
