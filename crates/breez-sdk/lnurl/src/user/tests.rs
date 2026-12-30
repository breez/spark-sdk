use super::shown_description;

#[test]
fn a_user_without_a_description_is_shown_the_default() {
    assert_eq!(
        shown_description("alice", "a.com", None),
        "Pay to alice@a.com"
    );
}

#[test]
fn a_description_the_user_gave_is_shown_as_it_is() {
    assert_eq!(shown_description("alice", "a.com", Some("Tips")), "Tips");
}
