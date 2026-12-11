use super::*;

fn url(text: &str) -> PostgresUrl {
    PostgresUrl::parse(text).expect("a Postgres URL")
}

fn message(error: StorageError) -> String {
    match error {
        StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            operation,
            message,
        } => {
            assert_eq!(operation, OPERATION);
            message
        }
        other => panic!("expected a refused setting, got {other:?}"),
    }
}

#[test]
fn a_url_without_sslmode_checks_the_certificate() {
    let settings =
        settings(&url("postgres://reader:s3cret@db.example.com:6543/kg")).expect("settings");
    assert_eq!(settings.tls, Tls::VerifyFull);
    assert_eq!(settings.config.get_ssl_mode(), SslMode::Require);
    assert_eq!(settings.config.get_user(), Some("reader"));
    assert_eq!(settings.config.get_dbname(), Some("kg"));
    assert_eq!(settings.config.get_ports(), &[6543]);
}

#[test]
fn sslmode_disable_sends_plain_text() {
    let settings =
        settings(&url("postgres://127.0.0.1:54322/postgres?sslmode=disable")).expect("settings");
    assert_eq!(settings.tls, Tls::Disable);
    assert_eq!(settings.config.get_ssl_mode(), SslMode::Disable);
}

#[test]
fn the_sslmodes_that_skip_the_certificate_are_refused() {
    for mode in ["require", "prefer", "allow", "verify-ca"] {
        let error = settings(&url(&format!("postgres://h/d?sslmode={mode}"))).expect_err(mode);
        assert!(message(error).starts_with("sslmode is disable or verify-full"));
    }
}

#[test]
fn a_parameter_that_could_set_session_state_is_refused_by_name_without_its_value() {
    let error = settings(&url("postgres://h/d?options=-csearch_path%3Dsecret_schema"))
        .expect_err("options");
    let message = message(error);
    assert!(message.contains("options"), "{message}");
    assert!(!message.contains("secret_schema"), "{message}");
}

#[test]
fn connect_timeout_takes_whole_seconds_above_zero() {
    let settings_of =
        |value: &str| settings(&url(&format!("postgres://h/d?connect_timeout={value}")));
    assert_eq!(
        settings_of("5")
            .expect("five seconds")
            .config
            .get_connect_timeout(),
        Some(&Duration::from_secs(5))
    );
    for bad in ["0", "-1", "1.5", "soon"] {
        let message = message(settings_of(bad).expect_err(bad));
        assert!(
            message.starts_with("connect_timeout is a whole number"),
            "{message}"
        );
    }
}

#[test]
fn the_settings_debug_output_prints_no_password() {
    let settings = settings(&url(
        "postgres://reader:s3cret-pw@h:5432/d?application_name=khive",
    ))
    .expect("settings");
    let debug = format!("{settings:?}");
    assert!(!debug.contains("s3cret-pw"), "{debug}");
    assert!(debug.contains("reader"), "{debug}");
}

#[test]
fn the_tls_configuration_builds_with_the_public_roots() {
    tls_config().expect("a TLS configuration");
    assert!(!webpki_roots::TLS_SERVER_ROOTS.is_empty());
}
