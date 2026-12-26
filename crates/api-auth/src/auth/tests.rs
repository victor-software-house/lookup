use insta::{allow_duplicates, assert_snapshot};
use rstest::rstest;

use super::SensitiveHeader;

#[rstest]
#[case::bearer(SensitiveHeader::from_bearer)]
#[case::raw(SensitiveHeader::from_raw)]
fn sensitive_header_redacts_debug_and_rejects_control_chars(
    #[case] build: fn(&str) -> Option<SensitiveHeader>,
) {
    let token = "example-token-value";
    let header = build(token).unwrap();
    allow_duplicates! {
        assert_snapshot!(format!("{header:?}"), @"SensitiveHeader(..)");
    }
    assert!(header.into_header().is_sensitive());

    let bad = format!("bad{}key", '\n');
    assert!(build(&bad).is_none());
}
