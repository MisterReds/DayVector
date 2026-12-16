use planner_mod_contract::{Error, Manifest, Permission, MAX_MANIFEST_BYTES};
use semver::Version;
use std::collections::BTreeSet;

const REVIEW: &str = include_str!("fixtures/review.json");
fn read(s: &str) -> Result<Manifest, Error> {
    Manifest::read(s.as_bytes(), &Version::new(1, 2, 0))
}

#[test]
fn revocation_takes_effect_and_action_is_namespaced() {
    let m = read(REVIEW).unwrap();
    let mut grants: BTreeSet<_> = m.requested_permissions().iter().copied().collect();
    assert_eq!(
        m.owned_buttons().collect::<Vec<_>>(),
        vec![("review", "Проверено")]
    );
    let change = m.authorize_own_action(true, &grants, "review").unwrap();
    assert_eq!(
        (change.package, change.key, change.value.as_bool()),
        ("org.example.review", "reviewed", Some(true))
    );
    assert_eq!(
        m.authorize_own_action(false, &grants, "review"),
        Err(Error::Disabled)
    );
    grants.remove(&Permission::OwnWrite);
    assert_eq!(
        m.authorize_own_action(true, &grants, "review"),
        Err(Error::MissingGrant)
    );
}
#[test]
fn rejects_paths_unknown_effects_incompatible_versions_and_wrong_types() {
    assert_eq!(
        read(&REVIEW.replace("org.example.review", "org.example../review")).unwrap_err(),
        Error::BadId
    );
    assert_eq!(
        read(&REVIEW.replace("set_own_field", "start_process")).unwrap_err(),
        Error::Syntax
    );
    assert_eq!(
        read(&REVIEW.replace(">=1.0.0 <2.0.0", ">=2.0.0")).unwrap_err(),
        Error::HostMismatch
    );
    assert_eq!(
        read(&REVIEW.replace("\"value\":true", "\"value\":42")).unwrap_err(),
        Error::BadValue
    );
    assert_eq!(
        read(&REVIEW.replace("\"field\":\"reviewed\"", "\"field\":\"other/reviewed\""))
            .unwrap_err(),
        Error::BadId
    );
}
#[test]
fn manifest_limits_are_enforced_before_deserialization() {
    assert_eq!(
        read(&" ".repeat(MAX_MANIFEST_BYTES + 1)).unwrap_err(),
        Error::Size
    );
    let deep = "[".repeat(40) + &"]".repeat(40);
    assert_eq!(read(&deep).unwrap_err(), Error::Depth);
}
