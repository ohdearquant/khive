use super::*;

/// A value no other part of a fixture contains, built at run time so the
/// source holds no credential-shaped URL.
fn marker() -> String {
    ["redact", "probe", "7q"].join("-")
}

fn url_with(userinfo: &str, rest: &str) -> String {
    format!("postgres://{userinfo}@{rest}")
}

#[test]
fn parses_every_part() {
    let secret = marker();
    let text = url_with(
        &format!("app:{secret}"),
        "db.example.net:6543/graph?sslmode=require&application_name=khive",
    );
    let url = PostgresUrl::parse(&text).unwrap();
    assert_eq!(url.user(), Some("app"));
    assert_eq!(url.password(), Some(secret.as_str()));
    assert_eq!(url.host(), "db.example.net");
    assert_eq!(url.port(), 6543);
    assert_eq!(url.database(), Some("graph"));
    assert_eq!(
        url.params(),
        &[
            ("sslmode".to_owned(), "require".to_owned()),
            ("application_name".to_owned(), "khive".to_owned()),
        ]
    );
}

#[test]
fn defaults_apply_when_parts_are_absent() {
    let url = PostgresUrl::parse("postgresql://localhost").unwrap();
    assert_eq!(url.user(), None);
    assert_eq!(url.password(), None);
    assert_eq!(url.host(), "localhost");
    assert_eq!(url.port(), DEFAULT_POSTGRES_PORT);
    assert_eq!(url.database(), None);
    assert!(url.params().is_empty());
    assert_eq!(url.server_identity(), "localhost:5432/");
}

#[test]
fn user_without_password_and_empty_password_are_kept_apart() {
    let url = PostgresUrl::parse(&url_with("reader", "h/db")).unwrap();
    assert_eq!(url.user(), Some("reader"));
    assert_eq!(url.password(), None);
    let url = PostgresUrl::parse(&url_with("reader:", "h/db")).unwrap();
    assert_eq!(url.password(), Some(""));
}

#[test]
fn percent_encoded_parts_are_decoded() {
    let url = PostgresUrl::parse(&url_with("a%40b:x%2Fy%3Az%40", "h/my%20db")).unwrap();
    assert_eq!(url.user(), Some("a@b"));
    assert_eq!(url.password(), Some("x/y:z@"));
    assert_eq!(url.database(), Some("my db"));
}

#[test]
fn bracketed_ipv6_host_with_and_without_port() {
    let url = PostgresUrl::parse("postgres://[::1]:7000/kg").unwrap();
    assert_eq!(url.host(), "::1");
    assert_eq!(url.port(), 7000);
    assert_eq!(url.server_identity(), "[::1]:7000/kg");
    let url = PostgresUrl::parse("postgres://[fe80::2]/kg").unwrap();
    assert_eq!(url.port(), DEFAULT_POSTGRES_PORT);
}

#[test]
fn server_identity_leaves_out_user_and_password() {
    let secret = marker();
    let url =
        PostgresUrl::parse(&url_with(&format!("owner:{secret}"), "pg.internal/graph")).unwrap();
    let identity = url.server_identity();
    assert_eq!(identity, "pg.internal:5432/graph");
    assert!(!identity.contains("owner"));
    assert!(!identity.contains(&secret));
}

#[test]
fn password_never_reaches_debug_or_display() {
    let secret = marker();
    let encoded = secret.replace('-', "%2D");
    for userinfo in [
        format!("app:{secret}"),
        format!("app:{encoded}"),
        format!(":{secret}"),
    ] {
        let url =
            PostgresUrl::parse(&url_with(&userinfo, "h:5433/db?sslmode=verify-full")).unwrap();
        assert_eq!(url.password(), Some(secret.as_str()));
        let shown = [
            format!("{url}"),
            format!("{url:?}"),
            format!("{url:#?}"),
            format!("{:?}", Some(url.clone())),
        ];
        for text in &shown {
            assert!(!text.contains(&secret), "{text}");
            assert!(!text.contains(&encoded), "{text}");
            assert!(text.contains("***"), "{text}");
        }
    }
}

#[test]
fn display_round_trips_a_url_without_password_or_query() {
    for text in [
        "postgres://app@db.example.net:6543/graph",
        "postgres://localhost:5432",
        "postgres://a%40b@h:1/my%20db",
        "postgres://[::1]:7000/kg",
    ] {
        let url = PostgresUrl::parse(text).unwrap();
        assert_eq!(PostgresUrl::parse(&url.to_string()).unwrap(), url, "{text}");
    }
}

#[test]
fn display_keeps_the_mask_where_a_password_was() {
    let secret = marker();
    let url = PostgresUrl::parse(&url_with(&format!("app:{secret}"), "h/db")).unwrap();
    assert_eq!(url.to_string(), "postgres://app:***@h:5432/db");
}

#[test]
fn query_parameter_values_never_reach_debug_or_display() {
    let secret = marker();
    let url = PostgresUrl::parse(&format!(
        "postgres://app@h/db?sslmode=require&application_name={secret}"
    ))
    .unwrap();
    assert_eq!(
        url.params(),
        [
            ("sslmode".to_owned(), "require".to_owned()),
            ("application_name".to_owned(), secret.clone()),
        ]
    );
    assert_eq!(
        url.to_string(),
        "postgres://app@h:5432/db?sslmode=***&application_name=***"
    );
    for text in [format!("{url:?}"), format!("{url:#?}")] {
        assert!(text.contains("sslmode"), "{text}");
        assert!(text.contains("application_name"), "{text}");
        assert!(!text.contains("require"), "{text}");
        assert!(!text.contains(&secret), "{text}");
        assert!(text.contains("***"), "{text}");
    }
}

#[test]
fn refusals_name_the_rule_and_quote_nothing() {
    let secret = marker();
    let cases = [
        (format!("mysql://u:{secret}@h/db"), PostgresUrlError::Scheme),
        (format!("u:{secret}@h/db"), PostgresUrlError::Scheme),
        (
            url_with(&format!("u:{secret}"), "/db"),
            PostgresUrlError::MissingHost,
        ),
        (
            url_with(&format!("u:{secret}"), ":5432/db"),
            PostgresUrlError::MissingHost,
        ),
        (
            url_with(&format!("u:{secret}"), "a,b/db"),
            PostgresUrlError::MultipleHosts,
        ),
        (
            url_with(&format!("u:{secret}"), "[::1/db"),
            PostgresUrlError::UnclosedIpv6Host,
        ),
        (
            url_with(&format!("u:{secret}"), "[::1]x/db"),
            PostgresUrlError::InvalidPort,
        ),
        (
            url_with(&format!("u:{secret}"), "h:0/db"),
            PostgresUrlError::InvalidPort,
        ),
        (
            url_with(&format!("u:{secret}"), "h:65536/db"),
            PostgresUrlError::InvalidPort,
        ),
        (
            url_with(&format!("u:{secret}"), "h:/db"),
            PostgresUrlError::InvalidPort,
        ),
        (
            url_with(&format!("u:{secret}"), "h:+5/db"),
            PostgresUrlError::InvalidPort,
        ),
        (
            url_with(&format!("u:{secret}%zz"), "h/db"),
            PostgresUrlError::InvalidEncoding { part: "password" },
        ),
        (
            url_with(&format!("u:{secret}%ff"), "h/db"),
            PostgresUrlError::InvalidEncoding { part: "password" },
        ),
        (
            format!("postgres://h/db?password={secret}"),
            PostgresUrlError::PasswordInQuery,
        ),
        (
            format!("postgres://h/db?sslpassword={secret}"),
            PostgresUrlError::PasswordInQuery,
        ),
        (
            format!("postgres://h/db?Password={secret}"),
            PostgresUrlError::PasswordInQuery,
        ),
        (
            format!("postgres://h/db?sslmode=require&PASSWORD={secret}"),
            PostgresUrlError::PasswordInQuery,
        ),
        (
            format!("postgres://h/db?SslPassword={secret}"),
            PostgresUrlError::PasswordInQuery,
        ),
        (
            format!("postgres://h/db?={secret}"),
            PostgresUrlError::EmptyQueryName,
        ),
    ];
    for (text, expected) in cases {
        let error = PostgresUrl::parse(&text).unwrap_err();
        assert_eq!(error, expected, "{expected}");
        for shown in [error.to_string(), format!("{error:?}")] {
            assert!(!shown.contains(&secret), "{shown}");
        }
    }
}

#[test]
fn schema_names_follow_the_unquoted_identifier_rule() {
    for name in [
        "khive",
        "_kg",
        "graph_2",
        &"a".repeat(MAX_POSTGRES_IDENTIFIER_BYTES),
    ] {
        assert_eq!(validate_postgres_schema_name(name), Ok(()), "{name}");
    }
    let cases = [
        (String::new(), PostgresSchemaNameError::Empty),
        (
            "a".repeat(MAX_POSTGRES_IDENTIFIER_BYTES + 1),
            PostgresSchemaNameError::TooLong,
        ),
        ("2graph".to_owned(), PostgresSchemaNameError::InvalidStart),
        ("Graph".to_owned(), PostgresSchemaNameError::InvalidStart),
        (
            "graph-1".to_owned(),
            PostgresSchemaNameError::InvalidCharacter,
        ),
        (
            "kg.private".to_owned(),
            PostgresSchemaNameError::InvalidCharacter,
        ),
        (
            "grAph".to_owned(),
            PostgresSchemaNameError::InvalidCharacter,
        ),
        (
            "g\u{e9}raph".to_owned(),
            PostgresSchemaNameError::InvalidCharacter,
        ),
        ("pg_khive".to_owned(), PostgresSchemaNameError::Reserved),
    ];
    for (name, expected) in cases {
        let error = validate_postgres_schema_name(&name).unwrap_err();
        assert_eq!(error, expected, "{name}");
        if !name.is_empty() {
            assert!(!error.to_string().contains(&name), "{error}");
        }
    }
}
