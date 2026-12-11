//! The connection settings a Postgres URL gives, and the client they open.

use std::sync::Arc;
use std::time::Duration;

use khive_storage::{PostgresUrl, StorageCapability, StorageError};
use tokio_postgres::config::SslMode;
use tokio_postgres::{Client, Config, NoTls};
use tokio_postgres_rustls::MakeRustlsConnect;

const OPERATION: &str = "postgres_connect";

/// How the client meets the server's TLS. `sslmode=verify-full`, the default, encrypts and checks
/// the server's certificate and name against the public root store; `sslmode=disable` sends
/// plain text, for a database on the same host or network. The modes that encrypt without
/// checking the certificate, or fall back to plain text, are refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tls {
    Disable,
    VerifyFull,
}

/// A client configuration and the TLS it uses. Its `Debug` output prints no password.
#[derive(Debug, Clone)]
pub(crate) struct Settings {
    pub(crate) config: Config,
    pub(crate) tls: Tls,
}

fn refused(message: String) -> StorageError {
    StorageError::InvalidInput {
        capability: StorageCapability::Sql,
        operation: OPERATION.into(),
        message,
    }
}

/// The settings a URL gives. The query parameters taken are `sslmode`, `application_name` and
/// `connect_timeout` (whole seconds above zero); any other parameter is refused by name, so
/// none can set session state such as `options`. No error quotes a parameter's value.
pub(crate) fn settings(url: &PostgresUrl) -> Result<Settings, StorageError> {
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
    config.ssl_mode(match tls {
        Tls::Disable => SslMode::Disable,
        Tls::VerifyFull => SslMode::Require,
    });
    Ok(Settings { config, tls })
}

fn tls_config() -> Result<rustls::ClientConfig, StorageError> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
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
            let connector = MakeRustlsConnect::new(tls_config()?);
            let (client, connection) = settings.config.connect(connector).await.map_err(driver)?;
            tokio::spawn(connection);
            Ok(client)
        }
    }
}

#[cfg(test)]
#[path = "connect_tests.rs"]
mod tests;
