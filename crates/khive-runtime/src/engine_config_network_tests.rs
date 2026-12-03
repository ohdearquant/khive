mod exec_network_section {
    use super::*;

    // ── [exec.network] (ADR-181 Amendments 13 and 14) ────────────────────────

    fn load(content: &str) -> Result<KhiveConfig, ConfigError> {
        let dir = tempfile::tempdir().unwrap();
        let path = write_toml(&dir, content);
        KhiveConfig::load(Some(&path)).map(|cfg| cfg.expect("file found"))
    }

    fn refused_naming(content: &str, key: &str) {
        let message = load(content)
            .expect_err(&format!("must be refused at load: {content}"))
            .to_string();
        assert!(message.contains(key), "{content} -> {message}");
    }

    /// Arm 60: the setting is on only where a parsed file sets it. A table
    /// without the key, a file without the table, and the configuration the
    /// runtime builds when no file is read all resolve it off.
    #[test]
    fn the_network_setting_is_off_unless_a_file_sets_it() {
        let omitted_key = load("[exec.network]\nos_builds = [\"26B118\"]\n").unwrap();
        assert!(!omitted_key.exec.network.enabled);
        let no_table = load("[exec]\nkeep = false\n").unwrap();
        assert!(!no_table.exec.network.enabled);
        assert_eq!(no_table.exec.network, ExecNetworkConfig::default());
        assert!(!ExecSectionConfig::default().network.enabled);
        // The daemon's base with no file selected, and the base it derives
        // from the environment, both take the exec section from this default.
        assert!(!crate::RuntimeConfig::default().exec.network.enabled);
        assert!(!crate::RuntimeConfig::no_embeddings().exec.network.enabled);
        // Control: a file that sets it reads on.
        let on = load("[exec.network]\nenabled = true\nos_builds = [\"26B118\"]\n").unwrap();
        assert!(on.exec.network.enabled);
        assert_eq!(on.exec.network.os_builds, ["26B118"]);
    }

    /// Arm 64: each refused case of Amendment 14 item 3 fails the load and
    /// names its key.
    #[test]
    fn exec_network_refuses_each_malformed_setting_naming_the_key() {
        refused_naming("[exec.network]\nenabled = \"true\"\nos_builds = [\"26B118\"]\n", "enabled");
        refused_naming("[exec.network]\nenabled = 1\nos_builds = [\"26B118\"]\n", "enabled");
        refused_naming("[exec.network]\nenabled = true\n", "network.os_builds");
        refused_naming("[exec.network]\nenabled = true\nos_builds = []\n", "network.os_builds");
        refused_naming(
            "[exec.network]\nenabled = false\nos_builds = []\nhosts = [\"example.com\"]\n",
            "hosts",
        );
        for enabled in ["true", "false"] {
            for build in [
                "26b118", "2B1", "266B118", "26B", "26B12345", "26B118A", "26B118ab", "26B118 ",
            ] {
                refused_naming(
                    &format!("[exec.network]\nenabled = {enabled}\nos_builds = [{build:?}]\n"),
                    "network.os_builds",
                );
            }
            // Controls: one and four following digits, and a lowercase suffix.
            for build in ["26B118", "26B1", "26B1234", "26B118a"] {
                let cfg = load(&format!(
                    "[exec.network]\nenabled = {enabled}\nos_builds = [{build:?}]\n"
                ))
                .unwrap_or_else(|error| panic!("{build} with enabled = {enabled}: {error}"));
                assert_eq!(cfg.exec.network.os_builds, [build]);
            }
        }
    }

    #[test]
    fn the_build_grammar_counts_its_digits() {
        for build in ["26B118", "26B1", "26B1234", "26B118a", "25A5"] {
            assert!(is_macos_build(build), "{build}");
        }
        for build in [
            "", "26", "26B", "2B1", "266B118", "26B12345", "26b118", "26B118A", "26B118ab",
            "26B118 ", " 26B118", "26BB118", "26B1é",
        ] {
            assert!(!is_macos_build(build), "{build:?}");
        }
    }
}
