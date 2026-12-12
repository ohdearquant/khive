use super::*;

#[test]
fn a_test_authorizer_delegate_runs_on_a_registered_connection() {
    let conn = registered(Connection::open_in_memory().unwrap());
    conn.test_authorizer(Some(|context: AuthContext<'_>| match context.action {
        rusqlite::hooks::AuthAction::Select => Authorization::Deny,
        _ => Authorization::Allow,
    }))
    .unwrap();
    assert!(
        conn.prepare("SELECT 1").is_err(),
        "the delegate denies SELECT"
    );
    conn.test_authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
        .unwrap();
    assert!(conn.prepare("SELECT 1").is_ok());
}

#[test]
fn a_test_authorizer_refuses_after_a_raw_authorizer_replaced_the_delegate() {
    let mut conn = registered(Connection::open_in_memory().unwrap());
    conn.authorizer(Some(|_: AuthContext<'_>| Authorization::Allow))
        .unwrap();
    let refused = conn.test_authorizer(Some(|_: AuthContext<'_>| Authorization::Deny));
    assert!(refused.is_err(), "the delegate would never run");
    assert!(slots(&conn).authorizer.lock().is_none());
}
