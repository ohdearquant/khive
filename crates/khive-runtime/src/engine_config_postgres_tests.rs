mod postgres_section {
    use super::*;

    // ── [postgres.<backend>] settings (ADR-228) ───────────────────────────────

    const BACKEND: &str = "[[backends]]\nname = \"main\"\nkind = \"postgres\"\nread_only = true\n";
    const SETTINGS: &str = "[postgres.main]\nurl_env = \"KHIVE_POSTGRES_URL\"\nschema = \"khive\"\n";

    fn load_err(content: &str) -> ConfigError {
        let dir = tempfile::tempdir().unwrap();
        let path = write_toml(&dir, content);
        KhiveConfig::load(Some(&path)).expect_err("a Postgres declaration is refused")
    }

    fn invalid_reason(err: &ConfigError, backend: &str) -> String {
        match config_error_root(err) {
            ConfigError::InvalidPostgresConfig { name, reason } if name == backend => {
                reason.clone()
            }
            other => panic!("expected InvalidPostgresConfig for {backend}, got {other:?}"),
        }
    }

    #[test]
    fn postgres_kind_and_settings_parse() {
        let config: KhiveConfig = toml::from_str(&format!("{BACKEND}\n{SETTINGS}")).unwrap();
        assert_eq!(config.backends.len(), 1);
        assert_eq!(config.backends[0].kind, BackendKind::Postgres);
        assert!(config.backends[0].read_only);
        assert!(config.backends[0].path.is_none());
        let settings = &config.postgres["main"];
        assert_eq!(settings.url_env, "KHIVE_POSTGRES_URL");
        assert_eq!(settings.schema, "khive");
    }

    fn load_result(content: &str) -> Result<Option<KhiveConfig>, ConfigError> {
        let dir = tempfile::tempdir().unwrap();
        let path = write_toml(&dir, content);
        KhiveConfig::load(Some(&path))
    }

    #[cfg(feature = "postgres")]
    #[test]
    fn a_valid_postgres_backend_loads_in_a_build_that_serves_it() {
        let config = load_result(&format!("{BACKEND}\n{SETTINGS}"))
            .expect("a valid Postgres backend loads")
            .expect("the file is read");
        assert_eq!(config.backends[0].kind, BackendKind::Postgres);
    }

    #[cfg(feature = "postgres")]
    #[test]
    fn a_project_reads_its_url_from_the_variable_url_env_names() {
        let config: KhiveConfig = toml::from_str(&format!("{BACKEND}\n{SETTINGS}")).unwrap();
        let settings = &config.postgres["main"];
        let backend = &config.backends[0];

        let unset = settings
            .project_from(backend, |_| None)
            .expect_err("an unset variable is refused");
        assert!(invalid_reason(&unset, "main").contains("KHIVE_POSTGRES_URL"));

        let marker = ["redact", "probe", "env"].join("-");
        let wrong = settings
            .project_from(backend, |_| Some(format!("mysql://app:{marker}@db.example.net/graph")))
            .expect_err("a URL that is not a Postgres URL is refused");
        assert!(invalid_reason(&wrong, "main").contains("KHIVE_POSTGRES_URL"));
        for shown in [wrong.to_string(), format!("{wrong:?}")] {
            assert!(!shown.contains(&marker), "{shown}");
        }

        let lookup = |name: &str| {
            (name == "KHIVE_POSTGRES_URL").then(|| "postgres://app@db.example.net/graph".to_owned())
        };
        let project = settings.project_from(backend, lookup).expect("project");
        assert_eq!(project.schema, "khive");
        assert_eq!(project.access, crate::PostgresOpenMode::ReadOnly);
        let mut writable = backend.clone();
        writable.read_only = false;
        let project = settings.project_from(&writable, lookup).expect("project");
        assert_eq!(project.access, crate::PostgresOpenMode::ReadWrite);
        assert!(project.options.root_cert_path.is_none());

        let with_ca: KhiveConfig = toml::from_str(&format!(
            "{BACKEND}\n{SETTINGS}root_cert_path = \"/etc/khive/ca.pem\"\n"
        ))
        .unwrap();
        let project = with_ca.postgres["main"]
            .project_from(backend, lookup)
            .expect("project");
        assert_eq!(
            project.options.root_cert_path.as_deref(),
            Some(std::path::Path::new("/etc/khive/ca.pem"))
        );
    }

    #[cfg(not(feature = "postgres"))]
    #[test]
    fn a_valid_postgres_backend_is_refused_by_name_at_load() {
        let err = load_err(&format!("{BACKEND}\n{SETTINGS}"));
        assert!(
            matches!(config_error_root(&err), ConfigError::PostgresBackendNotServed { name } if name == "main"),
            "{err:?}"
        );
        let message = err.to_string();
        assert!(message.contains("\"main\""), "{message}");
        assert!(message.contains("postgres"), "{message}");
    }

    #[test]
    fn a_config_without_postgres_loads_as_before() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("main.db");
        let path = write_toml(
            &dir,
            &format!(
                "[[backends]]\nname = \"main\"\nkind = \"sqlite\"\npath = {:?}\n",
                db.display().to_string()
            ),
        );
        let config = KhiveConfig::load(Some(&path)).unwrap().unwrap();
        assert_eq!(config.backends[0].kind, BackendKind::Sqlite);
        assert!(config.postgres.is_empty());
    }

    #[test]
    fn settings_must_name_a_postgres_backend() {
        let err = load_err(&format!("{BACKEND}\n{SETTINGS}[postgres.archive]\nurl_env = \"A\"\nschema = \"a\"\n"));
        assert!(invalid_reason(&err, "archive").contains("names no [[backends]] entry"));

        let err = load_err("[[backends]]\nname = \"main\"\nkind = \"memory\"\n\n[postgres.main]\nurl_env = \"A\"\nschema = \"a\"\n");
        assert!(invalid_reason(&err, "main").contains("names no [[backends]] entry"));

        let err = load_err("[postgres.main]\nurl_env = \"A\"\nschema = \"a\"\n");
        assert!(invalid_reason(&err, "main").contains("names no [[backends]] entry"));
    }

    #[test]
    fn a_postgres_backend_needs_its_settings() {
        let err = load_err(BACKEND);
        assert!(invalid_reason(&err, "main").contains("no [postgres.<name>] table"));
    }

    #[test]
    fn sqlite_only_fields_are_refused_on_a_postgres_backend() {
        for (field, line) in [
            ("path", "path = \"/var/lib/khive/main.db\""),
            ("cache_mb", "cache_mb = 64"),
            ("journal_mode", "journal_mode = \"wal\""),
            ("wal_ceiling_bytes", "wal_ceiling_bytes = 1048576"),
            ("disk_reserve_bytes", "disk_reserve_bytes = 1048576"),
            ("disk_guard_deadline_ms", "disk_guard_deadline_ms = 500"),
        ] {
            let err = load_err(&format!("{BACKEND}{line}\n\n{SETTINGS}"));
            let reason = invalid_reason(&err, "main");
            assert!(reason.contains(&format!("`{field}`")), "{field}: {reason}");
            assert!(reason.contains("SQLite backends only"), "{field}: {reason}");
        }
    }

    #[test]
    fn url_env_must_be_an_environment_variable_name() {
        for (line, accepted) in [
            ("url_env = \"DATABASE_URL\"", true),
            ("url_env = \"_pg_url2\"", true),
            ("url_env = \"\"", false),
            ("url_env = \"2URL\"", false),
            ("url_env = \"PG-URL\"", false),
            ("url_env = \"PG URL\"", false),
            ("", false),
        ] {
            let result = load_result(&format!(
                "{BACKEND}\n[postgres.main]\n{line}\nschema = \"khive\"\n"
            ));
            match result {
                Ok(_) => assert!(accepted && cfg!(feature = "postgres"), "{line}"),
                Err(err) if accepted => assert!(
                    !cfg!(feature = "postgres")
                        && matches!(
                            config_error_root(&err),
                            ConfigError::PostgresBackendNotServed { .. }
                        ),
                    "{line}: {err:?}"
                ),
                Err(err) => assert!(invalid_reason(&err, "main").contains("url_env"), "{line}"),
            }
        }
    }

    #[test]
    fn schema_must_be_a_plain_identifier() {
        for schema in ["", "Khive", "2kg", "kg-private", "kg.private", "pg_kg"] {
            let err = load_err(&format!(
                "{BACKEND}\n[postgres.main]\nurl_env = \"KHIVE_POSTGRES_URL\"\nschema = {schema:?}\n"
            ));
            assert!(invalid_reason(&err, "main").starts_with("schema: "), "{schema:?}");
        }
        let err = load_err(&format!(
            "{BACKEND}\n[postgres.main]\nurl_env = \"KHIVE_POSTGRES_URL\"\n"
        ));
        assert!(invalid_reason(&err, "main").starts_with("schema: "));
    }

    #[test]
    fn a_url_written_in_the_file_is_refused_without_being_quoted() {
        let marker = ["redact", "probe", "cfg"].join("-");
        let userinfo = format!("app:{marker}");
        let url = format!("postgres://{userinfo}@db.example.net/graph");
        let err = load_err(&format!(
            "{BACKEND}\n[postgres.main]\nurl = {url:?}\nurl_env = \"KHIVE_POSTGRES_URL\"\nschema = \"khive\"\n"
        ));
        let reason = invalid_reason(&err, "main");
        assert!(reason.contains("never written in the config file"), "{reason}");
        for shown in [err.to_string(), format!("{err:?}"), format!("{err:#?}")] {
            assert!(!shown.contains(&marker), "{shown}");
        }

        let config: KhiveConfig = toml::from_str(&format!(
            "{BACKEND}\n[postgres.main]\nurl = {url:?}\nurl_env = \"A\"\nschema = \"a\"\n"
        ))
        .unwrap();
        for shown in [format!("{config:?}"), format!("{:?}", config.postgres)] {
            assert!(!shown.contains(&marker), "{shown}");
        }
    }

    #[test]
    fn unknown_settings_keys_are_refused() {
        let err = load_err(&format!("{BACKEND}\n{SETTINGS}search_path = \"public\"\n"));
        assert!(err.to_string().contains("unknown field `search_path`"), "{err}");
    }

    #[test]
    fn root_cert_path_is_optional_and_refuses_empty() {
        let default_cfg: KhiveConfig = toml::from_str(&format!("{BACKEND}\n{SETTINGS}")).unwrap();
        assert!(default_cfg.postgres["main"].root_cert_path.is_none());

        let with_ca = format!("{BACKEND}\n{SETTINGS}root_cert_path = \"/etc/khive/ca.pem\"\n");
        let parsed: KhiveConfig = toml::from_str(&with_ca).unwrap();
        assert_eq!(
            parsed.postgres["main"].root_cert_path.as_deref(),
            Some(std::path::Path::new("/etc/khive/ca.pem"))
        );
        match (load_result(&with_ca), cfg!(feature = "postgres")) {
            (Ok(_), true) => {}
            (Ok(_), false) => panic!("a build without the postgres feature refuses the backend"),
            (Err(err), served) => assert!(
                !served
                    && matches!(config_error_root(&err), ConfigError::PostgresBackendNotServed { name } if name == "main"),
                "{err:?}"
            ),
        }

        let empty_ca = format!("{BACKEND}\n{SETTINGS}root_cert_path = \"\"\n");
        let err = load_err(&empty_ca);
        assert!(invalid_reason(&err, "main").contains("root_cert_path"));
    }
}
