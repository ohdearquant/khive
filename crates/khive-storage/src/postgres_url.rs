//! Postgres connection URL and schema name for the Postgres backend (ADR-228).
//!
//! Neither the password a URL carries nor any query parameter value reaches
//! `Debug` or `Display` output, and no error from this module quotes any part
//! of the text it was given.

use std::fmt;

use thiserror::Error;

/// The port a URL without one connects to.
pub const DEFAULT_POSTGRES_PORT: u16 = 5432;

/// The longest identifier Postgres keeps without truncating it.
pub const MAX_POSTGRES_IDENTIFIER_BYTES: usize = 63;

/// Why a Postgres URL was refused. No variant carries any of the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PostgresUrlError {
    #[error("a Postgres URL starts with postgres:// or postgresql://")]
    Scheme,
    #[error("a Postgres URL names a host")]
    MissingHost,
    #[error("a Postgres URL names one host; a list of hosts is not supported")]
    MultipleHosts,
    #[error("a bracketed IPv6 host in a Postgres URL is not closed")]
    UnclosedIpv6Host,
    #[error("the port in a Postgres URL is a number from 1 to 65535")]
    InvalidPort,
    #[error("the {part} in a Postgres URL is not valid percent-encoded UTF-8")]
    InvalidEncoding { part: &'static str },
    #[error("a Postgres URL carries no password as a query parameter; put it before the host")]
    PasswordInQuery,
    #[error("a query parameter in a Postgres URL has no name")]
    EmptyQueryName,
}

/// A parsed `postgres://` or `postgresql://` URL.
///
/// Form: `postgres://[user[:password]@]host[:port][/database][?name=value&...]`.
/// Each part is percent-decoded. The password is read only through
/// [`PostgresUrl::password`] and query parameter values only through
/// [`PostgresUrl::params`]; `Debug` and `Display` print `***` in place of the
/// password and of every query parameter value, whatever the parameter's name,
/// so `Display` does not reproduce a URL that has query parameters.
#[derive(Clone, PartialEq, Eq)]
pub struct PostgresUrl {
    user: Option<String>,
    password: Option<String>,
    host: String,
    port: u16,
    database: Option<String>,
    params: Vec<(String, String)>,
}

impl PostgresUrl {
    /// Parse a URL. The error names the rule the text broke and quotes none of it.
    pub fn parse(text: &str) -> Result<Self, PostgresUrlError> {
        let rest = text
            .strip_prefix("postgres://")
            .or_else(|| text.strip_prefix("postgresql://"))
            .ok_or(PostgresUrlError::Scheme)?;
        let (rest, query) = match rest.split_once('?') {
            Some((rest, query)) => (rest, Some(query)),
            None => (rest, None),
        };
        let (authority, path) = match rest.split_once('/') {
            Some((authority, path)) => (authority, Some(path)),
            None => (rest, None),
        };
        // The last `@` ends the user information, so a password may hold `@`
        // only percent-encoded and a host never does.
        let (userinfo, hostport) = match authority.rsplit_once('@') {
            Some((userinfo, hostport)) => (Some(userinfo), hostport),
            None => (None, authority),
        };
        let (user, password) = match userinfo {
            None => (None, None),
            Some(userinfo) => {
                let (user, password) = match userinfo.split_once(':') {
                    Some((user, password)) => (user, Some(password)),
                    None => (userinfo, None),
                };
                let user = non_empty(decode(user, "user name")?);
                let password = match password {
                    Some(password) => Some(decode(password, "password")?),
                    None => None,
                };
                (user, password)
            }
        };
        let (host, port) = split_host_port(hostport)?;
        let database = match path {
            Some(path) => non_empty(decode(path, "database name")?),
            None => None,
        };
        let mut params = Vec::new();
        if let Some(query) = query {
            for pair in query.split('&').filter(|pair| !pair.is_empty()) {
                let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                let name = decode(name, "query parameter name")?;
                if name.is_empty() {
                    return Err(PostgresUrlError::EmptyQueryName);
                }
                if name.eq_ignore_ascii_case("password") || name.eq_ignore_ascii_case("sslpassword")
                {
                    return Err(PostgresUrlError::PasswordInQuery);
                }
                params.push((name, decode(value, "query parameter value")?));
            }
        }
        Ok(Self {
            user,
            password,
            host,
            port,
            database,
            params,
        })
    }

    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    /// The password, for the client that opens the connection and nothing else.
    pub fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }

    /// The host name or address; an IPv6 address is returned without brackets.
    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn database(&self) -> Option<&str> {
        self.database.as_deref()
    }

    /// Query parameters in the order the URL gives them, with their real
    /// values; `Debug` and `Display` print `***` for each value.
    pub fn params(&self) -> &[(String, String)] {
        &self.params
    }

    /// The server and database this URL reaches, without the user or the
    /// password: `host:port/database`, with an IPv6 host in brackets and an
    /// empty database when the URL names none.
    pub fn server_identity(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!(
            "{host}:{}/{}",
            self.port,
            self.database.as_deref().unwrap_or("")
        )
    }
}

impl fmt::Display for PostgresUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("postgres://")?;
        if self.user.is_some() || self.password.is_some() {
            if let Some(user) = &self.user {
                write_encoded(f, user)?;
            }
            if self.password.is_some() {
                f.write_str(":***")?;
            }
            f.write_str("@")?;
        }
        if self.host.contains(':') {
            write!(f, "[{}]", self.host)?;
        } else {
            write_encoded(f, &self.host)?;
        }
        write!(f, ":{}", self.port)?;
        if let Some(database) = &self.database {
            f.write_str("/")?;
            write_encoded(f, database)?;
        }
        for (index, (name, _)) in self.params.iter().enumerate() {
            f.write_str(if index == 0 { "?" } else { "&" })?;
            write_encoded(f, name)?;
            f.write_str("=***")?;
        }
        Ok(())
    }
}

impl fmt::Debug for PostgresUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresUrl")
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database", &self.database)
            .field(
                "params",
                &self
                    .params
                    .iter()
                    .map(|(name, _)| (name.as_str(), "***"))
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// Why a Postgres schema name was refused. No variant carries the name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PostgresSchemaNameError {
    #[error("a schema name is not empty")]
    Empty,
    #[error("a schema name is at most {MAX_POSTGRES_IDENTIFIER_BYTES} bytes")]
    TooLong,
    #[error("a schema name starts with a lowercase ASCII letter or an underscore")]
    InvalidStart,
    #[error("a schema name holds only lowercase ASCII letters, digits and underscores")]
    InvalidCharacter,
    #[error("a schema name does not start with pg_, which Postgres reserves for its own schemas")]
    Reserved,
}

/// Check a schema name the backend qualifies every table with.
///
/// The accepted names need no quoting and mean the same thing quoted or not:
/// lowercase ASCII letters, digits and underscores, starting with a letter or
/// an underscore, at most 63 bytes, and not starting with `pg_`.
pub fn validate_postgres_schema_name(name: &str) -> Result<(), PostgresSchemaNameError> {
    let Some(first) = name.bytes().next() else {
        return Err(PostgresSchemaNameError::Empty);
    };
    if name.len() > MAX_POSTGRES_IDENTIFIER_BYTES {
        return Err(PostgresSchemaNameError::TooLong);
    }
    if !(first.is_ascii_lowercase() || first == b'_') {
        return Err(PostgresSchemaNameError::InvalidStart);
    }
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(PostgresSchemaNameError::InvalidCharacter);
    }
    if name.starts_with("pg_") {
        return Err(PostgresSchemaNameError::Reserved);
    }
    Ok(())
}

fn split_host_port(hostport: &str) -> Result<(String, u16), PostgresUrlError> {
    if hostport.contains(',') {
        return Err(PostgresUrlError::MultipleHosts);
    }
    let (host, port) = if let Some(bracketed) = hostport.strip_prefix('[') {
        let (host, after) = bracketed
            .split_once(']')
            .ok_or(PostgresUrlError::UnclosedIpv6Host)?;
        let port = match after {
            "" => None,
            after => Some(
                after
                    .strip_prefix(':')
                    .ok_or(PostgresUrlError::InvalidPort)?,
            ),
        };
        (host.to_owned(), port)
    } else {
        match hostport.rsplit_once(':') {
            Some((host, port)) => (decode(host, "host")?, Some(port)),
            None => (decode(hostport, "host")?, None),
        }
    };
    if host.is_empty() {
        return Err(PostgresUrlError::MissingHost);
    }
    let port = match port {
        None => DEFAULT_POSTGRES_PORT,
        Some(port) => {
            if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(PostgresUrlError::InvalidPort);
            }
            match port.parse::<u16>() {
                Ok(port) if port != 0 => port,
                _ => return Err(PostgresUrlError::InvalidPort),
            }
        }
    };
    Ok((host, port))
}

fn non_empty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

fn decode(text: &str, part: &'static str) -> Result<String, PostgresUrlError> {
    let invalid = PostgresUrlError::InvalidEncoding { part };
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = bytes.get(index + 1).and_then(|byte| hex_value(*byte));
            let low = bytes.get(index + 2).and_then(|byte| hex_value(*byte));
            match (high, low) {
                (Some(high), Some(low)) => out.push(high << 4 | low),
                _ => return Err(invalid),
            }
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).map_err(|_| invalid)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn write_encoded(f: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            write!(f, "{}", byte as char)?;
        } else {
            write!(f, "%{byte:02X}")?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "postgres_url_tests.rs"]
mod tests;
