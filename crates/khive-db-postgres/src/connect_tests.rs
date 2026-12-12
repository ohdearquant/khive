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
    let roots = load_root_cert_store(None).expect("public roots");
    assert_eq!(roots.len(), webpki_roots::TLS_SERVER_ROOTS.len());
    assert!(!roots.is_empty());
    tls_config(None).expect("a TLS configuration");
}

struct TempPemFile(PathBuf);

impl TempPemFile {
    fn write(contents: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!(
            "khive-pg-ca-test-{}-{}.pem",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::write(&path, contents).expect("write temp pem file");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempPemFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 6);
    out.push(tag);
    let len = content.len();
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xff {
        out.push(0x81);
        out.push(len as u8);
    } else {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xff) as u8);
    }
    out.extend_from_slice(content);
    out
}

fn der_sequence(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut body = Vec::new();
    for part in parts {
        body.extend_from_slice(part);
    }
    der_tlv(0x30, &body)
}

fn der_bit_string(bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(bytes.len() + 1);
    body.push(0x00); // zero unused bits
    body.extend_from_slice(bytes);
    der_tlv(0x03, &body)
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Build a throwaway self-signed X.509 v3 CA certificate in PEM form for testing.
fn self_signed_ca_pem(common_name: &str, serial: u8) -> String {
    // OID 1.3.101.112 (id-Ed25519)
    let ed25519_alg = der_sequence(&[der_tlv(0x06, &[0x2b, 0x65, 0x70])]);
    // Version v3: [0] EXPLICIT INTEGER 2
    let version = der_tlv(0xa0, &der_tlv(0x02, &[0x02]));
    let serial_num = der_tlv(0x02, &[serial]);
    // Name: SEQUENCE { SET { SEQUENCE { OID 2.5.4.3 (CN), UTF8String } } }
    let cn_attr = der_sequence(&[
        der_tlv(0x06, &[0x55, 0x04, 0x03]),
        der_tlv(0x0c, common_name.as_bytes()),
    ]);
    let name = der_sequence(&[der_tlv(0x31, &cn_attr)]);
    // Validity: UTCTime 2025-01-01 to 2035-01-01
    let validity = der_sequence(&[
        der_tlv(0x17, b"250101000000Z"),
        der_tlv(0x17, b"350101000000Z"),
    ]);
    // SubjectPublicKeyInfo: Ed25519 with a 32-byte key
    let mut pubkey = [0x42u8; 32];
    pubkey[0] = serial;
    let spki = der_sequence(&[ed25519_alg.clone(), der_bit_string(&pubkey)]);
    // BasicConstraints extension: OID 2.5.29.19, critical = TRUE, value = SEQUENCE { BOOLEAN TRUE }
    let bc_value = der_sequence(&[der_tlv(0x01, &[0xff])]);
    let bc_ext = der_sequence(&[
        der_tlv(0x06, &[0x55, 0x1d, 0x13]),
        der_tlv(0x01, &[0xff]),
        der_tlv(0x04, &bc_value),
    ]);
    let extensions = der_tlv(0xa3, &der_sequence(&[bc_ext]));

    let tbs = der_sequence(&[
        version,
        serial_num,
        ed25519_alg.clone(),
        name.clone(),
        validity,
        name,
        spki,
        extensions,
    ]);
    let sig = der_bit_string(&[0x11u8; 64]);
    let cert_der = der_sequence(&[tbs, ed25519_alg, sig]);

    let encoded = base64_encode(&cert_der);
    let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in encoded.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(line).expect("ascii base64"));
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    pem
}

fn root_cert_message(error: StorageError) -> String {
    match error {
        StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            operation,
            message,
        } => {
            assert_eq!(operation, ROOT_CERT_OPERATION);
            message
        }
        other => panic!("expected a refused root_cert setting, got {other:?}"),
    }
}

#[test]
fn a_pem_file_with_one_certificate_loads_only_that_root() {
    let pem = self_signed_ca_pem("khive-test-private-ca", 1);
    let file = TempPemFile::write(pem.as_bytes());

    let custom_roots = load_root_cert_store(Some(file.path())).expect("custom CA loads");
    assert_eq!(
        custom_roots.len(),
        1,
        "custom CA store must trust only the configured root and no bundled public roots"
    );
    let subjects = custom_roots.subjects();
    assert_eq!(subjects.len(), 1);
    assert!(
        subjects[0]
            .as_ref()
            .windows(b"khive-test-private-ca".len())
            .any(|w| w == b"khive-test-private-ca"),
        "expected custom CA subject in root store"
    );

    let public_roots = load_root_cert_store(None).expect("public roots");
    assert!(public_roots.len() > 1);
    assert!(
        !public_roots.subjects().iter().any(|dn| dn
            .as_ref()
            .windows(b"khive-test-private-ca".len())
            .any(|w| w == b"khive-test-private-ca")),
        "public roots must not include the throwaway private CA"
    );

    tls_config(Some(file.path())).expect("TLS config builds with custom CA");
}

#[test]
fn a_pem_file_with_multiple_certificates_loads_every_root() {
    let bundle = format!(
        "{}\n{}",
        self_signed_ca_pem("khive-test-ca-one", 1),
        self_signed_ca_pem("khive-test-ca-two", 2)
    );
    let file = TempPemFile::write(bundle.as_bytes());
    let roots = load_root_cert_store(Some(file.path())).expect("bundle loads");
    assert_eq!(roots.len(), 2);
    tls_config(Some(file.path())).expect("TLS config builds with custom CA bundle");
}

#[test]
fn missing_empty_and_garbage_root_cert_files_refuse_by_name() {
    let missing = std::env::temp_dir().join(format!(
        "khive-pg-ca-missing-{}.pem",
        uuid::Uuid::new_v4().simple()
    ));
    let msg = root_cert_message(tls_config(Some(&missing)).expect_err("missing file"));
    assert!(msg.contains("cannot read root certificate file"), "{msg}");

    let empty = TempPemFile::write(b"");
    let msg = root_cert_message(tls_config(Some(empty.path())).expect_err("empty file"));
    assert!(msg.contains("contains no PEM certificates"), "{msg}");

    let whitespace = TempPemFile::write(b"   \n\t\n");
    let msg = root_cert_message(tls_config(Some(whitespace.path())).expect_err("whitespace"));
    assert!(msg.contains("contains no PEM certificates"), "{msg}");

    let garbage = TempPemFile::write(b"not a pem certificate at all\n");
    let msg = root_cert_message(tls_config(Some(garbage.path())).expect_err("garbage"));
    assert!(msg.contains("contains no PEM certificates"), "{msg}");

    let bad_base64 = TempPemFile::write(
        b"-----BEGIN CERTIFICATE-----\n!!!not-base64!!!\n-----END CERTIFICATE-----\n",
    );
    let msg = root_cert_message(tls_config(Some(bad_base64.path())).expect_err("bad base64"));
    assert!(msg.contains("invalid PEM data"), "{msg}");

    let bad_der =
        TempPemFile::write(b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n");
    let msg = root_cert_message(tls_config(Some(bad_der.path())).expect_err("bad DER"));
    assert!(msg.contains("invalid X.509 certificate"), "{msg}");

    // A valid certificate followed by a corrupt certificate must refuse, not silently skip.
    let mixed = format!(
        "{}-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
        self_signed_ca_pem("khive-test-good-ca", 3)
    );
    let mixed_file = TempPemFile::write(mixed.as_bytes());
    let msg = root_cert_message(tls_config(Some(mixed_file.path())).expect_err("mixed bundle"));
    assert!(msg.contains("invalid X.509 certificate"), "{msg}");
}

#[test]
fn sslrootcert_in_url_is_refused_and_root_cert_path_requires_verify_full() {
    let error = settings(&url("postgres://h/d?sslrootcert=/etc/khive/private-ca.pem"))
        .expect_err("sslrootcert query param");
    let msg = message(error);
    assert!(msg.contains("sslrootcert"), "{msg}");
    assert!(!msg.contains("/etc/khive/private-ca.pem"), "{msg}");

    let empty_opt = OpenOptions {
        root_cert_path: Some(PathBuf::new()),
    };
    let msg = root_cert_message(
        settings_with_options(&url("postgres://h/d"), &empty_opt).expect_err("empty path"),
    );
    assert!(msg.contains("root_cert_path"), "{msg}");

    let ca_opt = OpenOptions {
        root_cert_path: Some(PathBuf::from("/etc/khive/ca.pem")),
    };
    let msg = root_cert_message(
        settings_with_options(&url("postgres://h/d?sslmode=disable"), &ca_opt)
            .expect_err("disable + root_cert_path"),
    );
    assert!(msg.contains("verify-full"), "{msg}");

    let valid = settings_with_options(&url("postgres://h/d"), &ca_opt).expect("verify-full + ca");
    assert_eq!(valid.tls, Tls::VerifyFull);
    assert_eq!(
        valid.root_cert_path.as_deref(),
        Some(Path::new("/etc/khive/ca.pem"))
    );
}
