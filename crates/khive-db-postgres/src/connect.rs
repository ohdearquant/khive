//! The connection settings a Postgres URL gives, and the client they open.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use khive_storage::{PostgresUrl, StorageCapability, StorageError};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::CertificateDer;
use tokio_postgres::config::SslMode;
use tokio_postgres::{Client, Config, NoTls};
use tokio_postgres_rustls::MakeRustlsConnect;

const OPERATION: &str = "postgres_connect";
const ROOT_CERT_OPERATION: &str = "postgres_root_cert";

/// Connection options passed alongside a [`PostgresUrl`] when opening a store.
///
/// Custom TLS root certificates are configured out of band here rather than as a URL query
/// parameter, so the URL parser keeps refusing unknown parameters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenOptions {
    /// Path to a PEM file of trusted root certificates for `sslmode=verify-full`.
    ///
    /// When `Some`, `verify-full` trusts only the certificates loaded from this file and no
    /// bundled public web roots. When `None`, `verify-full` uses the bundled public web roots.
    pub root_cert_path: Option<PathBuf>,
}

/// How the client meets the server's TLS. `sslmode=verify-full`, the default, encrypts and checks
/// the server's certificate and name against the public root store; `sslmode=disable` sends
/// plain text, for a database on the same host or network. The modes that encrypt without
/// checking the certificate, or fall back to plain text, are refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tls {
    Disable,
    VerifyFull,
}

/// A client configuration and the TLS it uses. Its `Debug` output prints no password. Two
/// settings are equal when every connection parameter, the TLS mode and the root certificate
/// path are: [`crate::PostgresPools`] keeps one pool per distinct value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Settings {
    pub(crate) config: Config,
    pub(crate) tls: Tls,
    pub(crate) root_cert_path: Option<PathBuf>,
}

fn refused(message: String) -> StorageError {
    StorageError::InvalidInput {
        capability: StorageCapability::Sql,
        operation: OPERATION.into(),
        message,
    }
}

fn root_cert_refused(message: String) -> StorageError {
    StorageError::InvalidInput {
        capability: StorageCapability::Sql,
        operation: ROOT_CERT_OPERATION.into(),
        message,
    }
}

/// The settings a URL gives with default [`OpenOptions`].
#[cfg(test)]
pub(crate) fn settings(url: &PostgresUrl) -> Result<Settings, StorageError> {
    settings_with_options(url, &OpenOptions::default())
}

/// The settings a URL and [`OpenOptions`] give. The query parameters taken are `sslmode`,
/// `application_name` and `connect_timeout` (whole seconds above zero); any other parameter is
/// refused by name, so none can set session state such as `options` or supply a CA path in the
/// URL. No error quotes a parameter's value.
pub(crate) fn settings_with_options(
    url: &PostgresUrl,
    options: &OpenOptions,
) -> Result<Settings, StorageError> {
    let mut config = Config::new();
    config.host(url.host()).port(url.port());
    if let Some(user) = url.user() {
        config.user(user);
    }
    if let Some(password) = url.password() {
        config.password(password);
    }
    if let Some(database) = url.database() {
        config.dbname(database);
    }
    let mut tls = Tls::VerifyFull;
    for (name, value) in url.params() {
        match name.as_str() {
            "sslmode" => {
                tls =
                    match value.as_str() {
                        "disable" => Tls::Disable,
                        "verify-full" => Tls::VerifyFull,
                        _ => return Err(refused(
                            "sslmode is disable or verify-full; the modes that do not check the \
                             server's certificate are not served"
                                .to_owned(),
                        )),
                    };
            }
            "application_name" => {
                config.application_name(value);
            }
            "connect_timeout" => {
                let seconds = value
                    .parse::<u64>()
                    .ok()
                    .filter(|seconds| *seconds > 0)
                    .ok_or_else(|| {
                        refused(
                            "connect_timeout is a whole number of seconds above zero".to_owned(),
                        )
                    })?;
                config.connect_timeout(Duration::from_secs(seconds));
            }
            other => {
                return Err(refused(format!(
                    "the query parameter {other} is not served; a URL takes sslmode, \
                     application_name and connect_timeout"
                )))
            }
        }
    }
    if let Some(path) = &options.root_cert_path {
        if path.as_os_str().is_empty() {
            return Err(root_cert_refused("root_cert_path is not empty".to_owned()));
        }
        if tls == Tls::Disable {
            return Err(root_cert_refused(
                "root_cert_path requires sslmode=verify-full and cannot be combined with \
                 sslmode=disable"
                    .to_owned(),
            ));
        }
    }
    config.ssl_mode(match tls {
        Tls::Disable => SslMode::Disable,
        Tls::VerifyFull => SslMode::Require,
    });
    Ok(Settings {
        config,
        tls,
        root_cert_path: options.root_cert_path.clone(),
    })
}

pub(crate) fn load_root_cert_store(
    root_cert_path: Option<&Path>,
) -> Result<rustls::RootCertStore, StorageError> {
    let Some(path) = root_cert_path else {
        return Ok(rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        });
    };
    if path.as_os_str().is_empty() {
        return Err(root_cert_refused("root_cert_path is not empty".to_owned()));
    }
    let bytes = std::fs::read(path).map_err(|error| {
        root_cert_refused(format!(
            "cannot read root certificate file {}: {error}",
            path.display()
        ))
    })?;
    let mut roots = rustls::RootCertStore::empty();
    for item in CertificateDer::pem_slice_iter(&bytes) {
        let cert = item.map_err(|error| {
            root_cert_refused(format!(
                "invalid PEM data in root certificate file {}: {error}",
                path.display()
            ))
        })?;
        roots.add(cert).map_err(|error| {
            root_cert_refused(format!(
                "invalid X.509 certificate in root certificate file {}: {error}",
                path.display()
            ))
        })?;
    }
    if roots.is_empty() {
        return Err(root_cert_refused(format!(
            "root certificate file {} contains no PEM certificates",
            path.display()
        )));
    }
    Ok(roots)
}

fn tls_config(root_cert_path: Option<&Path>) -> Result<rustls::ClientConfig, StorageError> {
    let roots = load_root_cert_store(root_cert_path)?;
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|error| StorageError::driver(StorageCapability::Sql, OPERATION, error))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(config)
}

/// Open a client. The connection runs on its own task until the client is dropped; a failure
/// there reaches the caller as the error of its next statement.
pub(crate) async fn connect(settings: &Settings) -> Result<Client, StorageError> {
    let driver = |error| StorageError::driver(StorageCapability::Sql, OPERATION, error);
    match settings.tls {
        Tls::Disable => {
            let (client, connection) = settings.config.connect(NoTls).await.map_err(driver)?;
            tokio::spawn(connection);
            Ok(client)
        }
        Tls::VerifyFull => {
            let connector = MakeRustlsConnect::new(tls_config(settings.root_cert_path.as_deref())?);
            let (client, connection) = settings.config.connect(connector).await.map_err(driver)?;
            tokio::spawn(connection);
            Ok(client)
        }
    }
}

#[cfg(test)]
#[path = "connect_tests.rs"]
mod tests;
