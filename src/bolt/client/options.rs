//! What the application chooses: the credentials, the options of the
//! connection and those of a transaction.

use std::fmt;
use std::num::NonZeroU32;
use std::time::Duration;

use super::ClientError;
use super::message::{Extra, record, text};
use crate::api::Parameters;
use crate::bolt::Version;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::types::Value;

/// The credentials of a connection.
///
/// They are sent as they are: on a connection without TLS, everyone on the
/// way can read them. `Debug` shows the scheme only.
#[derive(Clone, PartialEq)]
pub struct Auth(Vec<(&'static str, Value)>);

impl Auth {
    fn scheme(name: &str) -> Auth {
        Auth(vec![("scheme", text(name))])
    }

    fn with(mut self, key: &'static str, v: &str) -> Auth {
        self.0.push((key, text(v)));
        self
    }

    /// No authentication: the scheme `none`.
    #[must_use]
    pub fn none() -> Auth {
        Auth::scheme("none")
    }

    /// A user name and a password: the scheme `basic`.
    #[must_use]
    pub fn basic(user: &str, password: &str) -> Auth {
        Auth::scheme("basic")
            .with("principal", user)
            .with("credentials", password)
    }

    /// A token, such as one of single sign-on: the scheme `bearer`.
    #[must_use]
    pub fn bearer(token: &str) -> Auth {
        Auth::scheme("bearer").with("credentials", token)
    }

    /// Any other scheme, with the parameters that it defines.
    #[must_use]
    pub fn custom(
        scheme: &str,
        principal: &str,
        credentials: &str,
        realm: Option<&str>,
        parameters: &Parameters,
    ) -> Auth {
        let mut auth = Auth::scheme(scheme)
            .with("principal", principal)
            .with("credentials", credentials);
        if let Some(realm) = realm {
            auth = auth.with("realm", realm);
        }
        if !parameters.is_empty() {
            auth.0.push(("parameters", record(parameters)));
        }
        auth
    }

    pub(super) fn into_extra(self) -> Extra {
        self.0
    }
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scheme = self.0.first().map(|(_, v)| v);
        f.debug_struct("Auth")
            .field("scheme", &scheme)
            .finish_non_exhaustive()
    }
}

/// The options of [`Client::connect_with`](super::Client::connect_with).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientOptions {
    /// The lowest version of Bolt to accept, major and minor; 5.0 by
    /// default.
    ///
    /// Nothing protects the choice of the version without TLS: whoever is
    /// between the two sides can make them agree on the oldest one. When the
    /// server is known to have a later version, require it here. The
    /// credentials are sent only after this check.
    pub minimum_version: (u8, u8),
    /// The most records of one `PULL`: 1 000 by default, as in the official
    /// drivers. The client asks for more when the application has read
    /// them.
    pub fetch_size: NonZeroU32,
    /// The name and version of the application, which the server may log;
    /// those of lpg by default.
    pub user_agent: String,
    /// Tests: the only version to propose.
    #[cfg(test)]
    pub(super) only: Option<Version>,
}

/// `lpg` and its version, the product that `HELLO` names.
pub(super) const PRODUCT: &str = concat!("lpg/", env!("CARGO_PKG_VERSION"));

impl Default for ClientOptions {
    fn default() -> ClientOptions {
        ClientOptions {
            minimum_version: (5, 0),
            // neo4j-go-driver @ 3e4c961 `bolt5.go:51`, neo4j-python-driver
            // @ 00b0ec4 `_conf.py:379`.
            fetch_size: NonZeroU32::new(1000).expect("not zero"),
            user_agent: PRODUCT.to_owned(),
            #[cfg(test)]
            only: None,
        }
    }
}

impl ClientOptions {
    /// The only version to propose; `None` outside tests.
    pub(super) fn only(&self) -> Option<Version> {
        #[cfg(test)]
        return self.only;
        #[cfg(not(test))]
        None
    }
}

/// The options of an auto-commit statement or of an explicit transaction.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TxOptions {
    /// The transaction sees the commits that these bookmarks name.
    pub bookmarks: Vec<String>,
    /// The time limit, which the server applies; a part of a millisecond
    /// counts as a whole one. `None` is the server's default, and zero, on
    /// Neo4j, no limit.
    pub timeout: Option<Duration>,
    /// Metadata that the server shows with the transaction.
    pub metadata: Parameters,
    /// Whether the transaction only reads.
    pub read_only: bool,
    /// The database; `None` is the server's default. For an lpg server, the
    /// path of a graph or of a schema.
    pub database: Option<String>,
    /// The user to act as.
    pub impersonated_user: Option<String>,
}

impl TxOptions {
    pub(super) fn extra(&self) -> Result<Extra, ClientError> {
        let mut out = Extra::new();
        if !self.bookmarks.is_empty() {
            let all = self.bookmarks.iter().map(|b| text(b)).collect();
            out.push(("bookmarks", Value::List(all)));
        }
        if let Some(t) = self.timeout {
            let ms = i64::try_from(t.as_nanos().div_ceil(1_000_000)).map_err(|_| {
                ClientError::Request(Error::new(
                    codes::C22N11,
                    "invalid argument: the timeout has more than 2^63 - 1 milliseconds",
                ))
            })?;
            out.push(("tx_timeout", Value::Int(ms)));
        }
        if !self.metadata.is_empty() {
            out.push(("tx_metadata", record(&self.metadata)));
        }
        if self.read_only {
            out.push(("mode", text("r")));
        }
        if let Some(db) = &self.database {
            out.push(("db", text(db)));
        }
        if let Some(user) = &self.impersonated_user {
            out.push(("imp_user", text(user)));
        }
        Ok(out)
    }
}
