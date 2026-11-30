//! IMAP inbound connector.
//!
//! Fetches new messages from the INBOX since a given timestamp. TLS is always
//! required; plaintext IMAP connections are rejected. Credentials are supplied
//! at construction time from environment variables.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use khive_channel::ChannelError;
use mail_parser::MessageParser;
use tokio_util::compat::TokioAsyncReadCompatExt;
use tracing::instrument;

use crate::backoff::ImapSingleFlight;
use crate::config::{DEFAULT_IMAP_MAX_MESSAGE_BYTES, DEFAULT_IMAP_MAX_PAGE_BYTES};
use crate::oauth::{TokenProvider, XOAuth2Authenticator};

use super::RawEmail;

const IMAP_COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
const IMAP_BODY_BYTES_PER_SECOND: u64 = 512 * 1024;

fn body_fetch_timeout(rfc822_size: u32) -> Duration {
    let bytes = u64::from(rfc822_size);
    let transfer_seconds =
        bytes / IMAP_BODY_BYTES_PER_SECOND + u64::from(bytes % IMAP_BODY_BYTES_PER_SECOND != 0);
    Duration::from_secs(IMAP_COMMAND_TIMEOUT.as_secs() + transfer_seconds)
}

/// IMAP session type using TLS over a compat-wrapped tokio stream.
type ImapSession = async_imap::Session<
    async_native_tls::TlsStream<tokio_util::compat::Compat<tokio::net::TcpStream>>,
>;

/// Durable IMAP poll progress: the mailbox's `UIDVALIDITY` epoch plus the
/// greatest UID durably handled within that epoch (issue #449).
///
/// `NonZeroU32` mirrors the wire invariant: IMAP's own `UIDVALIDITY` and
/// `UID` values are never zero (see [`validate_uid_validity`] and
/// [`select_uid_page`]'s zero-UID rejection).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ImapProgress {
    pub(crate) uid_validity: Option<NonZeroU32>,
    pub(crate) last_seen_uid: Option<NonZeroU32>,
}

/// One page of IMAP fetch results plus the progress the caller should adopt
/// once the page is durably handled.
///
/// `emails` carries exactly one [`SelectedMessage`] per selected UID (khive
/// #449 High fix): every selected UID gets a durable terminal disposition
/// before `next_progress` is allowed to advance past it, so a single
/// permanently malformed message can never starve later UIDs.
pub(crate) struct ImapFetchPage {
    pub(crate) emails: Vec<SelectedMessage>,
    pub(crate) next_progress: ImapProgress,
    pub(crate) interruption: Option<ChannelError>,
}

/// Why a selected UID could not be parsed into a [`RawEmail`] (khive #449
/// High fix). Distinguishes the two permanent-failure shapes so the
/// downstream quarantine record carries an accurate reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MalformedReason {
    /// The `UID FETCH` response carried no RFC822 body for this UID.
    MissingBody,
    /// An RFC822 body was present but `mail_parser` could not parse it.
    ParseFailure,
    /// The RFC 822 size exceeds the configured inbound message limit.
    TooLarge,
}

impl std::fmt::Display for MalformedReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            MalformedReason::MissingBody => "missing-body",
            MalformedReason::ParseFailure => "parse-failure",
            MalformedReason::TooLarge => "too-large",
        })
    }
}

/// The terminal disposition of one selected UID: either a successfully
/// parsed message, or a durable quarantine marker for a UID that could not
/// be parsed (khive #449 High fix). Every selected UID produces exactly one
/// of these -- never silently dropped, never left without a disposition.
pub(crate) enum SelectedMessage {
    Email(Box<RawEmail>),
    Malformed {
        uid: u32,
        /// Stable `imap:{host}:{uidvalidity}:{uid}` dedup key, precomputed
        /// here since a malformed message has no parsed headers to derive
        /// it from.
        imap_external_id: String,
        reason: MalformedReason,
        /// RFC 822 bytes returned by IMAP, when a body was present but could
        /// not be parsed. `None` means the server returned no body at all.
        raw_bytes: Option<Vec<u8>>,
    },
}

/// Internal trait for IMAP fetch operations.
///
/// Allows unit tests to substitute a mock without a live IMAP server.
#[async_trait]
pub(crate) trait ImapConnector: Send + Sync + 'static {
    /// Fetch a sorted, deduplicated, progress-bound page of messages.
    ///
    /// `progress` is the caller's last-known `(UIDVALIDITY, high-water)`
    /// pair; the connector never advances past an incompletely-handled page
    /// (see [`process_selected_page`]).
    async fn fetch_page(
        &self,
        since: DateTime<Utc>,
        limit: usize,
        progress: ImapProgress,
    ) -> Result<ImapFetchPage, ChannelError>;
}

/// IMAP authentication configuration (basic or OAuth2 XOAUTH2).
enum ImapAuthConfig {
    /// Standard IMAP LOGIN with username and password.
    Basic { username: String, password: String },
    /// IMAP AUTHENTICATE XOAUTH2 with a bearer token fetched from the provider.
    OAuth {
        /// Mailbox address used as the `user=` field in the XOAUTH2 SASL string.
        mailbox: String,
        token_provider: Arc<TokenProvider>,
    },
}

/// Production IMAP connector backed by `async-imap` with native TLS.
pub(crate) struct LiveImap {
    host: String,
    port: u16,
    auth: ImapAuthConfig,
    max_message_bytes: usize,
    max_page_bytes: usize,
    /// Per-credential single-flight guard (#605): at most one concurrent
    /// connection attempt for this `LiveImap` (i.e. this credential) proceeds;
    /// a bounded semaphore is the only way to widen the cap later.
    single_flight: ImapSingleFlight,
}

impl LiveImap {
    /// Create a connector using basic IMAP LOGIN credentials.
    pub(crate) fn new(
        host: impl Into<String>,
        port: u16,
        username: impl Into<String>,
        password: impl Into<String>,
        max_message_bytes: usize,
        max_page_bytes: usize,
    ) -> Self {
        Self {
            host: host.into(),
            port,
            auth: ImapAuthConfig::Basic {
                username: username.into(),
                password: password.into(),
            },
            max_message_bytes,
            max_page_bytes,
            single_flight: ImapSingleFlight::new(),
        }
    }

    /// Create a connector using XOAUTH2 (Exchange Online app-only flow).
    ///
    /// `mailbox` is the address used in the SASL `user=` field.
    /// async-imap 0.9's `Client::authenticate("XOAUTH2", authenticator)` is used;
    /// the authenticator's `process()` returns the raw SASL bytes which async-imap
    /// base64-encodes before sending.
    pub(crate) fn new_oauth(
        host: impl Into<String>,
        port: u16,
        mailbox: impl Into<String>,
        token_provider: Arc<TokenProvider>,
        max_message_bytes: usize,
        max_page_bytes: usize,
    ) -> Self {
        Self {
            host: host.into(),
            port,
            auth: ImapAuthConfig::OAuth {
                mailbox: mailbox.into(),
                token_provider,
            },
            max_message_bytes,
            max_page_bytes,
            single_flight: ImapSingleFlight::new(),
        }
    }

    async fn connect(&self) -> Result<ImapSession, ChannelError> {
        // TCP connect with 10s timeout.
        let tcp = tokio::time::timeout(
            Duration::from_secs(10),
            tokio::net::TcpStream::connect((self.host.as_str(), self.port)),
        )
        .await
        .map_err(|_| ChannelError::Transport("IMAP TCP connect timed out (10s)".into()))?
        .map_err(|e| ChannelError::Transport(format!("IMAP TCP connect failed: {e}")))?;

        // Wrap with compat layer so async-native-tls (futures-io) can use the stream.
        let tcp_compat = tcp.compat();

        // TLS handshake with 15s timeout.
        let tls_connector = async_native_tls::TlsConnector::new();
        let tls_stream = tokio::time::timeout(
            Duration::from_secs(15),
            tls_connector.connect(&self.host, tcp_compat),
        )
        .await
        .map_err(|_| ChannelError::Auth("IMAP TLS handshake timed out (15s)".into()))?
        .map_err(|e| ChannelError::Auth(format!("IMAP TLS handshake failed: {e}")))?;

        let mut client = async_imap::Client::new(tls_stream);

        // Consume the server greeting before issuing any command. `Client::new`
        // (unlike `async_imap::connect`) does not read it, and an unconsumed
        // greeting desyncs the response parser: the first command's reply reads
        // the `* OK ...` greeting instead of its own tagged response, then blocks
        // waiting for a reply that never arrives (surfaces as the auth timeout).
        // Direct-TLS on 993 always sends a greeting (unlike STARTTLS on 143).
        match tokio::time::timeout(Duration::from_secs(15), client.read_response())
            .await
            .map_err(|_| ChannelError::Transport("IMAP greeting read timed out (15s)".into()))?
        {
            Some(Ok(_)) => {}
            Some(Err(e)) => {
                return Err(ChannelError::Transport(format!(
                    "IMAP greeting read failed: {e}"
                )));
            }
            None => {
                return Err(ChannelError::Transport(
                    "IMAP connection closed before greeting".into(),
                ));
            }
        }

        // Authenticate with 15s timeout, dispatching on auth mode.
        let session: ImapSession = match &self.auth {
            ImapAuthConfig::Basic { username, password } => {
                tokio::time::timeout(Duration::from_secs(15), client.login(username, password))
                    .await
                    .map_err(|_| ChannelError::Auth("IMAP login timed out (15s)".into()))?
                    .map_err(|(e, _)| ChannelError::Auth(format!("IMAP login failed: {e}")))?
            }
            ImapAuthConfig::OAuth {
                mailbox,
                token_provider,
            } => {
                // Fetch (or return cached) bearer token before the IMAP handshake.
                // XOAuth2Authenticator::process returns the raw SASL bytes;
                // async-imap 0.9 base64-encodes them in do_auth_handshake (client.rs:282).
                let token = token_provider.get_token().await?;
                let authenticator = XOAuth2Authenticator {
                    mailbox: mailbox.clone(),
                    token: token.clone(),
                };
                match tokio::time::timeout(
                    Duration::from_secs(15),
                    client.authenticate("XOAUTH2", authenticator),
                )
                .await
                .map_err(|_| {
                    ChannelError::Auth("IMAP XOAUTH2 authenticate timed out (15s)".into())
                })? {
                    Ok(session) => session,
                    Err((e, _)) => {
                        // A token the server refused is dropped so the next
                        // poll fetches a new one instead of repeating the
                        // refusal until the cached deadline passes. A lost
                        // connection or an unparsable reply says nothing about
                        // the token, so it stays cached. Any tagged `NO` to
                        // AUTHENTICATE counts, a temporary `[UNAVAILABLE]`
                        // included: providers differ in whether a refused
                        // bearer carries a response code, and dropping a good
                        // token costs one refresh where keeping a refused one
                        // repeats the refusal on every poll.
                        if matches!(e, async_imap::error::Error::No(_)) {
                            token_provider.invalidate(&token).await;
                        }
                        return Err(ChannelError::Auth(format!(
                            "IMAP XOAUTH2 authenticate failed: {e}"
                        )));
                    }
                }
            }
        };

        Ok(session)
    }
}

#[async_trait]
impl ImapConnector for LiveImap {
    #[instrument(skip(self), fields(imap_host = %self.host))]
    async fn fetch_page(
        &self,
        since: DateTime<Utc>,
        limit: usize,
        progress: ImapProgress,
    ) -> Result<ImapFetchPage, ChannelError> {
        self.fetch_page_with_connection(since, limit, progress, self.connect())
            .await
    }
}

impl LiveImap {
    async fn fetch_page_with_connection<T, F>(
        &self,
        since: DateTime<Utc>,
        limit: usize,
        progress: ImapProgress,
        connection: F,
    ) -> Result<ImapFetchPage, ChannelError>
    where
        T: futures::AsyncRead + futures::AsyncWrite + Unpin + std::fmt::Debug + Send,
        F: std::future::Future<Output = Result<async_imap::Session<T>, ChannelError>> + Send,
    {
        // Single-flight (#605): hold this credential's one permit for the
        // full connect-through-logout lifecycle below, so a second concurrent
        // call (e.g. a future caller widening the poll loop's concurrency)
        // waits for this connection to finish instead of opening a second one
        // against the same mailbox.
        let _permit = self.single_flight.acquire().await;
        let mut session = connection.await?;

        // EXAMINE opens INBOX read-only and returns the Mailbox struct; UIDVALIDITY is needed
        // for stable per-message dedup keys of the form `imap:{host}:{uidvalidity}:{uid}`.
        let mailbox = tokio::time::timeout(IMAP_COMMAND_TIMEOUT, session.examine("INBOX"))
            .await
            .map_err(|_| ChannelError::Transport("IMAP EXAMINE INBOX timed out (15s)".into()))?
            .map_err(|e| ChannelError::Transport(format!("IMAP EXAMINE INBOX failed: {e}")))?;
        let uid_validity = validate_uid_validity(mailbox.uid_validity)?;

        let Some(query) = uid_search_query(since, uid_validity, progress) else {
            // Current epoch's high-water is already at u32::MAX: nothing more
            // to search, and the epoch/high-water are unchanged.
            let _ = tokio::time::timeout(IMAP_COMMAND_TIMEOUT, session.logout()).await;
            return Ok(ImapFetchPage {
                emails: vec![],
                next_progress: progress,
                interruption: None,
            });
        };

        let uid_set = tokio::time::timeout(IMAP_COMMAND_TIMEOUT, session.uid_search(query))
            .await
            .map_err(|_| ChannelError::Transport("IMAP UID SEARCH timed out (15s)".into()))?
            .map_err(|e| ChannelError::Transport(format!("IMAP UID SEARCH failed: {e}")))?;

        let selected =
            select_uid_page(uid_set.into_iter().collect(), limit, uid_validity, progress)?;

        if selected.is_empty() {
            let _ = tokio::time::timeout(IMAP_COMMAND_TIMEOUT, session.logout()).await;
            let next = next_progress(uid_validity, progress, &selected);
            return Ok(ImapFetchPage {
                emails: vec![],
                next_progress: next,
                interruption: None,
            });
        }

        let uid_str = selected
            .iter()
            .map(|u| u.get().to_string())
            .collect::<Vec<_>>()
            .join(",");

        let fetched_sizes: Vec<(Option<u32>, Option<u32>)> =
            tokio::time::timeout(IMAP_COMMAND_TIMEOUT, async {
                let mut stream = session
                    .uid_fetch(&uid_str, "RFC822.SIZE")
                    .await
                    .map_err(|e| {
                        ChannelError::Transport(format!("IMAP UID FETCH size failed: {e}"))
                    })?;

                let mut collected = Vec::new();
                while let Some(msg) = stream.try_next().await.map_err(|e| {
                    ChannelError::Transport(format!("IMAP size fetch stream error: {e}"))
                })? {
                    collected.push((msg.uid, msg.size));
                }
                Ok::<_, ChannelError>(collected)
            })
            .await
            .map_err(|_| ChannelError::Transport("IMAP UID FETCH size timed out (15s)".into()))??;
        let plan = plan_size_page(
            &selected,
            fetched_sizes,
            self.max_message_bytes,
            self.max_page_bytes,
        )?;

        let mut fetched_raw = Vec::new();
        let mut processed = Vec::new();
        let mut oversized = plan.oversized;
        let mut page_bytes = 0usize;
        let mut interruption = None;
        for uid in plan.selected {
            if oversized.contains(&uid.get()) {
                processed.push(uid);
                continue;
            }

            let Some(&rfc822_size) = plan.body_sizes.get(&uid.get()) else {
                return Err(ChannelError::Transport(format!(
                    "IMAP size plan has no RFC822.SIZE for UID {}; page rejected",
                    uid.get()
                )));
            };
            let remaining = self.max_page_bytes - page_bytes;
            let allowed = self.max_message_bytes.min(remaining);
            let body_query = format!("BODY.PEEK[]<0.{}>", allowed + 1);
            let uid_str = uid.get().to_string();
            let body_timeout = body_fetch_timeout(rfc822_size);
            let body_result = tokio::time::timeout(body_timeout, async {
                let mut stream = session
                    .uid_fetch(&uid_str, &body_query)
                    .await
                    .map_err(|e| {
                        ChannelError::Transport(format!("IMAP UID FETCH body failed: {e}"))
                    })?;
                let mut response = None;
                while let Some(msg) = stream.try_next().await.map_err(|e| {
                    ChannelError::Transport(format!("IMAP body fetch stream error: {e}"))
                })? {
                    if msg.uid != Some(uid.get()) {
                        tracing::warn!(host = %self.host, uid = ?msg.uid, "ignoring unrequested IMAP body response");
                        continue;
                    }
                    let raw = msg.body();
                    let len = raw.map_or(0, |bytes| bytes.len());
                    let body = if len > allowed {
                        None
                    } else {
                        raw.map(|bytes| bytes.to_vec())
                    };
                    if response.replace((body, len)).is_some() {
                        return Err(ChannelError::Transport(format!(
                            "IMAP UID FETCH returned duplicate responses for selected UID {}",
                            uid.get()
                        )));
                    }
                }
                response.ok_or_else(|| {
                    ChannelError::Transport(format!(
                        "IMAP UID FETCH did not return a response for selected UID {}; page rejected",
                        uid.get()
                    ))
                })
            })
            .await;
            let (body, body_len) = match body_result {
                Ok(result) => result?,
                Err(_) => {
                    let error = ChannelError::Transport(format!(
                        "IMAP UID FETCH body timed out ({}s) for UID {uid} (UIDVALIDITY {uid_validity})",
                        body_timeout.as_secs()
                    ));
                    if processed.is_empty() {
                        return Err(error);
                    }
                    interruption = Some(error);
                    break;
                }
            };

            if body_len > allowed {
                if allowed < self.max_message_bytes {
                    break;
                }
                oversized.insert(uid.get());
                processed.push(uid);
                continue;
            }
            page_bytes += body_len;
            fetched_raw.push((Some(uid.get()), body));
            processed.push(uid);
        }

        if interruption.is_none() {
            let _ = tokio::time::timeout(IMAP_COMMAND_TIMEOUT, session.logout()).await;
        } else {
            // The timed-out command may still be in flight. Drop the session without another command.
            drop(session);
        }

        let emails = process_selected_page(
            uid_validity,
            &processed,
            fetched_raw,
            &oversized,
            &self.host,
        )?;
        let next = next_progress(uid_validity, progress, &processed);
        Ok(ImapFetchPage {
            emails,
            next_progress: next,
            interruption,
        })
    }
}

struct ImapSizePlan {
    selected: Vec<NonZeroU32>,
    oversized: HashSet<u32>,
    body_sizes: HashMap<u32, u32>,
}

fn plan_size_page(
    selected: &[NonZeroU32],
    fetched_sizes: Vec<(Option<u32>, Option<u32>)>,
    max_message_bytes: usize,
    max_page_bytes: usize,
) -> Result<ImapSizePlan, ChannelError> {
    let mut by_uid = HashMap::new();
    for (uid, size) in fetched_sizes {
        let Some(uid) = uid.filter(|&uid| selected.iter().any(|selected| selected.get() == uid))
        else {
            continue;
        };
        if by_uid.insert(uid, size).is_some() {
            return Err(ChannelError::Transport(format!(
                "IMAP UID FETCH returned duplicate sizes for selected UID {uid}"
            )));
        }
    }

    let mut planned = Vec::new();
    let mut oversized = HashSet::new();
    let mut body_sizes = HashMap::new();
    let mut page_bytes = 0usize;
    for &uid in selected {
        let rfc822_size = by_uid.remove(&uid.get()).flatten().ok_or_else(|| {
            ChannelError::Transport(format!(
                "IMAP UID FETCH did not return RFC822.SIZE for selected UID {}; page rejected",
                uid.get()
            ))
        })?;
        let size = rfc822_size as usize;

        if size > max_message_bytes {
            oversized.insert(uid.get());
        } else if size > max_page_bytes - page_bytes {
            break;
        } else {
            page_bytes += size;
            body_sizes.insert(uid.get(), rfc822_size);
        }
        planned.push(uid);
    }
    Ok(ImapSizePlan {
        selected: planned,
        oversized,
        body_sizes,
    })
}

/// Reject a missing or zero `UIDVALIDITY` before any search/fetch is issued.
///
/// UIDVALIDITY is required to form the stable `imap:{host}:{uidvalidity}:{uid}`
/// dedup key and to bind durable high-water progress to the correct epoch;
/// without it we cannot safely identify, deduplicate, or page messages.
fn validate_uid_validity(uid_validity: Option<u32>) -> Result<NonZeroU32, ChannelError> {
    uid_validity.and_then(NonZeroU32::new).ok_or_else(|| {
        ChannelError::Transport(
            "IMAP EXAMINE did not return a valid UIDVALIDITY; \
             cannot safely deduplicate messages — poll aborted"
                .to_string(),
        )
    })
}

/// Build the `UID SEARCH` criteria string for the current epoch and progress.
///
/// Returns `None` when the current epoch matches stored progress and the
/// high-water is already `u32::MAX` (the epoch is exhausted; no search is
/// issued). Otherwise: same epoch with a known high-water searches strictly
/// above it (`UID {h+1}:*`); a new/changed epoch, or a same epoch with no
/// high-water yet, searches by date (`SINCE <since>`), ignoring any high-water
/// from a different epoch.
fn uid_search_query(
    since: DateTime<Utc>,
    current_uid_validity: NonZeroU32,
    progress: ImapProgress,
) -> Option<String> {
    if progress.uid_validity == Some(current_uid_validity) {
        match progress.last_seen_uid {
            Some(h) if h.get() == u32::MAX => None,
            Some(h) => Some(format!("UID {}:*", h.get().saturating_add(1))),
            None => Some(format!("SINCE {}", since.format("%d-%b-%Y"))),
        }
    } else {
        Some(format!("SINCE {}", since.format("%d-%b-%Y")))
    }
}

/// Normalize a raw `UID SEARCH` result into a bounded, deterministic page.
///
/// Order: reject any zero UID (protocol-invalid); sort ascending; deduplicate;
/// when the epoch matches stored progress, retain only UIDs strictly above the
/// high-water as a defensive re-check; then truncate to `limit`.
fn select_uid_page(
    mut uids: Vec<u32>,
    limit: usize,
    current_uid_validity: NonZeroU32,
    progress: ImapProgress,
) -> Result<Vec<NonZeroU32>, ChannelError> {
    if uids.contains(&0) {
        return Err(ChannelError::Transport(
            "IMAP UID SEARCH returned a zero UID, which is protocol-invalid".to_string(),
        ));
    }
    uids.sort_unstable();
    uids.dedup();

    if progress.uid_validity == Some(current_uid_validity) {
        if let Some(high_water) = progress.last_seen_uid {
            uids.retain(|&u| u > high_water.get());
        }
    }

    uids.truncate(limit);

    Ok(uids
        .into_iter()
        .map(|u| NonZeroU32::new(u).expect("zero UIDs already rejected above"))
        .collect())
}

/// Compute the checkpoint candidate after selecting (not yet validating) a page.
///
/// A non-empty selection advances to `(current epoch, max selected UID)`. An
/// empty selection under an unchanged epoch leaves `prior` untouched (nothing
/// to commit — avoids a write every poll). An empty selection under a new or
/// changed epoch still replaces the obsolete epoch, with `high_water: None`,
/// so a stale epoch's high-water is never silently reused.
fn next_progress(
    current_uid_validity: NonZeroU32,
    prior: ImapProgress,
    selected: &[NonZeroU32],
) -> ImapProgress {
    match selected.iter().map(|u| u.get()).max() {
        Some(max) => ImapProgress {
            uid_validity: Some(current_uid_validity),
            last_seen_uid: NonZeroU32::new(max),
        },
        None if prior.uid_validity == Some(current_uid_validity) => prior,
        None => ImapProgress {
            uid_validity: Some(current_uid_validity),
            last_seen_uid: None,
        },
    }
}

/// Validate a selected page and build the [`SelectedMessage`] list in UID order.
/// Every UID needs either one body response or a size-based quarantine marker.
/// A gap or duplicate body response fails the page (no partial advancement);
/// a missing or unparseable body gets a durable `Malformed` disposition.
/// See `crates/khive-channel-email/docs/api/imap-connector.md`.
pub(crate) fn process_selected_page(
    uid_validity: NonZeroU32,
    selected_uids: &[NonZeroU32],
    fetched_raw: Vec<(Option<u32>, Option<Vec<u8>>)>,
    oversized: &HashSet<u32>,
    host: &str,
) -> Result<Vec<SelectedMessage>, ChannelError> {
    let mut by_uid: HashMap<u32, Option<Vec<u8>>> = HashMap::new();
    for (uid_opt, body_opt) in fetched_raw {
        let Some(uid) = uid_opt.filter(|&u| u != 0) else {
            continue;
        };
        if !selected_uids.iter().any(|s| s.get() == uid) {
            tracing::warn!(host = %host, uid, "ignoring unrequested IMAP fetch response");
            continue;
        }
        if by_uid.insert(uid, body_opt).is_some() {
            return Err(ChannelError::Transport(format!(
                "IMAP UID FETCH returned duplicate responses for selected UID {uid}"
            )));
        }
    }

    let mut result = Vec::with_capacity(selected_uids.len());
    for &uid in selected_uids {
        let uid = uid.get();
        let imap_external_id = format!("imap:{host}:{}:{uid}", uid_validity.get());
        if oversized.contains(&uid) {
            result.push(SelectedMessage::Malformed {
                uid,
                imap_external_id,
                reason: MalformedReason::TooLarge,
                raw_bytes: None,
            });
            continue;
        }
        let entry = by_uid.remove(&uid).ok_or_else(|| {
            ChannelError::Transport(format!(
                "IMAP UID FETCH did not return a response for selected UID {uid}; \
                 page rejected, not partially advanced"
            ))
        })?;
        let message = match entry {
            None => {
                tracing::warn!(
                    host = %host,
                    uid,
                    "IMAP UID FETCH returned no RFC822 body for selected UID; quarantining"
                );
                SelectedMessage::Malformed {
                    uid,
                    imap_external_id,
                    reason: MalformedReason::MissingBody,
                    raw_bytes: None,
                }
            }
            Some(raw) => match parse_raw_bytes(uid, &raw, host, uid_validity.get()) {
                Some(email) => SelectedMessage::Email(Box::new(email)),
                None => {
                    tracing::warn!(
                        host = %host,
                        uid,
                        "failed to parse RFC822 bytes for selected UID; quarantining"
                    );
                    SelectedMessage::Malformed {
                        uid,
                        imap_external_id,
                        reason: MalformedReason::ParseFailure,
                        raw_bytes: Some(raw),
                    }
                }
            },
        };
        result.push(message);
    }
    Ok(result)
}

/// Subject text with every run of whitespace collapsed to one ASCII space and
/// the ends trimmed. Subjects are display text, so this loses nothing a client
/// shows; it removes the boundary whitespace that encoded-word decoding adds.
pub(crate) fn normalize_subject(subject: &str) -> String {
    subject.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parse raw RFC 822 bytes into a `RawEmail`.
///
/// `host` and `uidvalidity` are combined with `uid` to form the stable
/// `imap_external_id` dedup key. This avoids relying on the `Message-ID`
/// header, which is optional and could be absent or spoofed.
pub(crate) fn parse_raw_bytes(
    uid: u32,
    raw: &[u8],
    host: &str,
    uidvalidity: u32,
) -> Option<RawEmail> {
    let parser = MessageParser::default();
    let msg = parser.parse(raw)?;

    // Stable dedup key: imap:{host}:{uidvalidity}:{uid}.
    // Always set; never depends on Message-ID.
    let imap_external_id = format!("imap:{host}:{uidvalidity}:{uid}");

    // Preserve non-ASCII mailbox characters for the sender allowlist. Unicode
    // lowercasing can turn a distinct local part (for example K) into ASCII k.
    // Collect all From addresses as addr-specs (display names stripped by mail_parser).
    let from_addrs: Vec<String> = msg
        .from()
        .map(|addrs| {
            addrs
                .iter()
                .filter_map(|a| a.address())
                .map(|s| s.to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default();

    // Sender header (RFC 5322: single mailbox; first entry is the canonical one).
    let sender_addr: Option<String> = msg
        .sender()
        .and_then(|a| a.first())
        .and_then(|a| a.address())
        .map(|s| s.to_ascii_lowercase());

    let to: Vec<String> = msg
        .to()
        .map(|addrs| {
            addrs
                .iter()
                .filter_map(|a| a.address())
                .map(|s| s.to_lowercase())
                .collect()
        })
        .unwrap_or_default();

    // Collapse whitespace runs in the decoded subject. mail-parser's unstructured
    // header decoder inserts a separator between an encoded-word and the text
    // that follows it even when the raw header carries none, so a subject sent
    // as `=?utf-8?Q?...=E8=AE=B0_?=(tail` (the space encoded inside the word, no
    // separator after it) decodes with two spaces at that boundary. A reply that
    // echoes the decoded string gains one more space on every round trip, and
    // mail clients then thread each hop as a new conversation.
    let subject = normalize_subject(msg.subject().unwrap_or_default());

    let date = msg
        .date()
        .and_then(|d| DateTime::from_timestamp(d.to_timestamp(), 0));

    let body_text = msg.body_text(0).map(|s| s.to_string());

    let body_html = msg.body_html(0).map(|s| s.to_string());

    // Collect headers into a flat lowercase map (first occurrence wins). Id-list
    // headers (Message-ID, In-Reply-To, References, ...) route through
    // mail-parser's `parse_id`, which returns `HeaderValue::Text` for exactly one
    // id but `HeaderValue::TextList` for two or more (mail-parser 0.9.4
    // `parsers/fields/id.rs`) -- a `References` chain with an ancestor beyond the
    // immediate parent is exactly that shape. Both variants are joined into a
    // single RFC 5322 whitespace-separated value here so the chain survives;
    // every other header shape (addresses, dates, ...) is dropped exactly as
    // before.
    let mut headers: HashMap<String, String> = HashMap::new();
    for header in msg.headers() {
        let key = header.name().to_lowercase();
        if let std::collections::hash_map::Entry::Vacant(e) = headers.entry(key) {
            match header.value() {
                mail_parser::HeaderValue::Text(v) => {
                    e.insert(v.to_string());
                }
                mail_parser::HeaderValue::TextList(list) => {
                    e.insert(
                        list.iter()
                            .map(|v| v.as_ref())
                            .collect::<Vec<_>>()
                            .join(" "),
                    );
                }
                _ => {}
            }
        }
    }

    // Every Authentication-Results occurrence, in document order (topmost
    // first), verbatim. Collected separately from `headers` above because that
    // map keeps only the first occurrence of a header name; the attribution
    // gate needs every occurrence to find the topmost one carrying the
    // configured trust anchor (ADR-056 Amendment 2026-07-02).
    let mut authentication_results: Vec<String> = Vec::new();
    for header in msg.headers() {
        if !header.name().eq_ignore_ascii_case("authentication-results") {
            continue;
        }
        match header.value() {
            mail_parser::HeaderValue::Text(v) => authentication_results.push(v.to_string()),
            mail_parser::HeaderValue::TextList(list) => authentication_results.push(
                list.iter()
                    .map(|v| v.as_ref())
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            _ => {}
        }
    }

    Some(RawEmail {
        uid,
        raw_bytes: raw.to_vec(),
        imap_external_id,
        from_addrs,
        sender_addr,
        to,
        subject,
        date,
        body_text,
        body_html,
        headers,
        authentication_results,
    })
}

/// IMAP fetcher wrapping an `ImapConnector`.
pub struct ImapFetcher {
    pub(crate) inner: Arc<dyn ImapConnector>,
    /// In-memory compatibility cursor for [`Self::fetch_since`] callers (e.g.
    /// direct library use outside the daemon poll loop, and this crate's own
    /// tests). Progress-based within one process, but never persisted — the
    /// daemon's durable checkpoint path goes through [`Self::fetch_page`]
    /// with an explicit [`ImapProgress`] loaded from storage instead.
    legacy_progress: tokio::sync::Mutex<ImapProgress>,
}

impl ImapFetcher {
    /// Create a production fetcher using basic IMAP LOGIN credentials.
    pub fn new(host: impl Into<String>, port: u16, username: &str, password: &str) -> Self {
        Self::new_with_limits(
            host,
            port,
            username,
            password,
            DEFAULT_IMAP_MAX_MESSAGE_BYTES,
            DEFAULT_IMAP_MAX_PAGE_BYTES,
        )
    }

    pub(crate) fn new_with_limits(
        host: impl Into<String>,
        port: u16,
        username: &str,
        password: &str,
        max_message_bytes: usize,
        max_page_bytes: usize,
    ) -> Self {
        Self {
            inner: Arc::new(LiveImap::new(
                host,
                port,
                username,
                password,
                max_message_bytes,
                max_page_bytes,
            )),
            legacy_progress: tokio::sync::Mutex::new(ImapProgress::default()),
        }
    }

    /// Create a production fetcher using XOAUTH2 (Exchange Online app-only flow).
    pub fn new_oauth(
        host: impl Into<String>,
        port: u16,
        mailbox: impl Into<String>,
        token_provider: Arc<TokenProvider>,
    ) -> Self {
        Self::new_oauth_with_limits(
            host,
            port,
            mailbox,
            token_provider,
            DEFAULT_IMAP_MAX_MESSAGE_BYTES,
            DEFAULT_IMAP_MAX_PAGE_BYTES,
        )
    }

    pub(crate) fn new_oauth_with_limits(
        host: impl Into<String>,
        port: u16,
        mailbox: impl Into<String>,
        token_provider: Arc<TokenProvider>,
        max_message_bytes: usize,
        max_page_bytes: usize,
    ) -> Self {
        Self {
            inner: Arc::new(LiveImap::new_oauth(
                host,
                port,
                mailbox,
                token_provider,
                max_message_bytes,
                max_page_bytes,
            )),
            legacy_progress: tokio::sync::Mutex::new(ImapProgress::default()),
        }
    }

    /// Create a fetcher wrapping a custom connector (for testing).
    #[cfg(test)]
    pub(crate) fn with_connector(connector: impl ImapConnector) -> Self {
        Self {
            inner: Arc::new(connector),
            legacy_progress: tokio::sync::Mutex::new(ImapProgress::default()),
        }
    }

    /// Fetch messages received since `since`, up to `limit` items.
    ///
    /// Maintains an in-memory `(UIDVALIDITY, high-water)` cursor across calls
    /// on this `ImapFetcher` instance, advancing it only when the underlying
    /// fetch succeeds. This makes repeated standalone calls progress-based
    /// within one process without requiring a durable checkpoint; the daemon
    /// poll loop uses [`Self::fetch_page`] with an explicit stored checkpoint
    /// instead.
    pub(crate) async fn fetch_since(
        &self,
        since: DateTime<Utc>,
        limit: usize,
    ) -> Result<Vec<SelectedMessage>, ChannelError> {
        let mut progress = self.legacy_progress.lock().await;
        let page = self.inner.fetch_page(since, limit, *progress).await?;
        if let Some(error) = page.interruption {
            return Err(error);
        }
        *progress = page.next_progress;
        Ok(page.emails)
    }

    /// Fetch one explicit-progress page (crate-internal: used by
    /// `EmailChannel::poll_page` with a durable checkpoint loaded from
    /// storage, bypassing the in-memory `legacy_progress` cursor entirely).
    pub(crate) async fn fetch_page(
        &self,
        since: DateTime<Utc>,
        limit: usize,
        progress: ImapProgress,
    ) -> Result<ImapFetchPage, ChannelError> {
        self.inner.fetch_page(since, limit, progress).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockImap {
        emails: Vec<RawEmail>,
    }

    impl MockImap {
        fn with_emails(emails: Vec<RawEmail>) -> Self {
            Self { emails }
        }
    }

    #[async_trait]
    impl ImapConnector for MockImap {
        async fn fetch_page(
            &self,
            _since: DateTime<Utc>,
            _limit: usize,
            _progress: ImapProgress,
        ) -> Result<ImapFetchPage, ChannelError> {
            Ok(ImapFetchPage {
                emails: self
                    .emails
                    .clone()
                    .into_iter()
                    .map(|e| SelectedMessage::Email(Box::new(e)))
                    .collect(),
                next_progress: ImapProgress::default(),
                interruption: None,
            })
        }
    }

    fn make_email(uid: u32, imap_id: &str, from_addr: &str) -> RawEmail {
        RawEmail {
            uid,
            raw_bytes: Vec::new(),
            imap_external_id: imap_id.to_string(),
            from_addrs: vec![from_addr.to_string()],
            sender_addr: None,
            to: vec!["me@example.com".to_string()],
            subject: "Test".to_string(),
            date: None,
            body_text: Some("body".to_string()),
            body_html: None,
            headers: HashMap::new(),
            authentication_results: Vec::new(),
        }
    }

    #[tokio::test]
    async fn mock_imap_returns_emails() {
        let emails = vec![make_email(
            1,
            "imap:mail.example.com:12345:1",
            "alice@example.com",
        )];
        let fetcher = ImapFetcher::with_connector(MockImap::with_emails(emails));
        let result = fetcher.fetch_since(Utc::now(), 50).await.unwrap();
        assert_eq!(result.len(), 1);
        let SelectedMessage::Email(email) = &result[0] else {
            panic!("expected a parsed email, got a malformed disposition");
        };
        assert_eq!(email.imap_external_id, "imap:mail.example.com:12345:1");
        assert_eq!(email.from_addrs, vec!["alice@example.com"]);
    }

    #[tokio::test]
    async fn mock_imap_returns_empty_when_no_messages() {
        let fetcher = ImapFetcher::with_connector(MockImap::with_emails(vec![]));
        let result = fetcher.fetch_since(Utc::now(), 50).await.unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn parse_raw_bytes_extracts_all_from_addresses() {
        // RFC 5322 allows multiple addresses in From.
        let raw = b"From: alice@example.com, bob@example.com\r\n\
                    To: me@example.com\r\n\
                    Subject: Multi-From test\r\n\
                    \r\n\
                    body";
        let email = parse_raw_bytes(42, raw, "imap.example.com", 9999).unwrap();
        assert_eq!(email.imap_external_id, "imap:imap.example.com:9999:42");
        assert_eq!(email.from_addrs.len(), 2);
        assert!(email.from_addrs.contains(&"alice@example.com".to_string()));
        assert!(email.from_addrs.contains(&"bob@example.com".to_string()));
    }

    #[test]
    fn parse_raw_bytes_collapses_whitespace_at_encoded_word_boundary_in_subject() {
        // Raw shape captured from a mail client's reply: the folded header puts
        // the encoded-word on its own line, the space between the CJK run and
        // the ASCII tail is encoded INSIDE the word (`_`), and no separator
        // follows `?=`. The intended subject has exactly one space there.
        // (`\x20` keeps the fold's leading space: a `\` continuation strips
        // the next line's leading whitespace.)
        let raw = b"From: alice@example.com\r\n\
                    To: me@example.com\r\n\
                    Subject: Re:\r\n\
                    \x20=?utf-8?Q?=E4=BC=9A=E8=AE=AE=E7=BA=AA=E8=A6=81_?=(Q3\r\n\
                    \x20planning + budget)\r\n\
                    \r\n\
                    body";
        let email = parse_raw_bytes(1, raw, "imap.example.com", 1).unwrap();
        assert_eq!(email.subject, "Re: 会议纪要 (Q3 planning + budget)");

        // Control: a plain ASCII subject is untouched.
        let raw = minimal_rfc822("alice@example.com", "Re: plain (Q3 planning + budget)");
        let email = parse_raw_bytes(2, &raw, "imap.example.com", 1).unwrap();
        assert_eq!(email.subject, "Re: plain (Q3 planning + budget)");
    }

    #[test]
    fn parse_raw_bytes_preserves_multi_id_references() {
        // mail-parser 0.9.4's `parse_id` returns `HeaderValue::TextList` (not
        // `Text`) once a header holds 2+ ids -- a `References` chain with an
        // ancestor beyond the immediate parent is exactly that shape. The raw
        // parse path must not drop it down to a single (or zero) ids.
        let raw = b"From: alice@example.com\r\n\
                    To: me@example.com\r\n\
                    Subject: Multi-id References test\r\n\
                    References: <grandparent1@example.com> <grandparent2@example.com>\r\n\
                    \r\n\
                    body";
        let email = parse_raw_bytes(9, raw, "imap.example.com", 4242).unwrap();
        assert_eq!(
            email.references(),
            Some("grandparent1@example.com grandparent2@example.com"),
            "both ancestor ids must survive the raw IMAP parse, not just the first"
        );
    }

    #[test]
    fn parse_raw_bytes_extracts_sender_header() {
        let raw = b"From: alice@example.com\r\n\
                    Sender: sender@example.com\r\n\
                    To: me@example.com\r\n\
                    Subject: Sender test\r\n\
                    \r\n\
                    body";
        let email = parse_raw_bytes(7, raw, "imap.example.com", 1).unwrap();
        assert_eq!(email.sender_addr.as_deref(), Some("sender@example.com"));
    }

    #[test]
    fn parse_raw_bytes_stable_id_without_message_id() {
        // Message has no Message-ID header; imap_external_id must still be set.
        let raw = b"From: alice@example.com\r\n\
                    To: me@example.com\r\n\
                    Subject: No Message-ID\r\n\
                    \r\n\
                    body";
        let email = parse_raw_bytes(3, raw, "imap.example.com", 5555).unwrap();
        assert_eq!(email.imap_external_id, "imap:imap.example.com:5555:3");
        assert!(!email.imap_external_id.is_empty());
    }

    #[test]
    fn parse_raw_bytes_strips_angle_brackets_from_real_in_reply_to() {
        // Real RFC 822 bytes routed through mail_parser (not a synthetic
        // RawEmail/headers map like the tests below) — pins the bracket-
        // stripping behavior that comm.ingest's bracket-toggle matching
        // depends on. mail_parser's id parser (used for
        // In-Reply-To/Message-ID/References) strips the `<...>` envelope
        // for the single-ancestor case, so the headers map must carry the
        // bracket-free form.
        let raw = b"From: alice@example.com\r\n\
                    To: me@example.com\r\n\
                    Subject: Re: original thread\r\n\
                    Message-ID: <reply-id@khive.ai>\r\n\
                    In-Reply-To: <some-id@khive.ai>\r\n\
                    Date: Wed, 1 Jul 2026 10:00:00 +0000\r\n\
                    \r\n\
                    This is a reply.";
        let email = parse_raw_bytes(11, raw, "imap.example.com", 42).unwrap();
        assert_eq!(
            email.headers.get("in-reply-to").map(String::as_str),
            Some("some-id@khive.ai"),
            "mail_parser must strip angle brackets for the single-ancestor case"
        );
        assert_eq!(
            email.correlation(),
            Some("some-id@khive.ai"),
            "correlation() falls through to in_reply_to when X-Khive-Thread-ID is absent"
        );
    }

    #[test]
    fn parse_raw_bytes_correlation_prefers_khive_thread_id_when_present() {
        let raw = b"From: alice@example.com\r\n\
                    To: me@example.com\r\n\
                    Subject: Re: original thread\r\n\
                    Message-ID: <reply-id@khive.ai>\r\n\
                    In-Reply-To: <some-id@khive.ai>\r\n\
                    X-Khive-Thread-ID: thread-uuid-123\r\n\
                    Date: Wed, 1 Jul 2026 10:00:00 +0000\r\n\
                    \r\n\
                    This is a reply.";
        let email = parse_raw_bytes(12, raw, "imap.example.com", 42).unwrap();
        assert_eq!(
            email.correlation(),
            Some("thread-uuid-123"),
            "correlation() must prefer X-Khive-Thread-ID over In-Reply-To"
        );
    }

    #[test]
    fn parse_raw_bytes_collects_single_authentication_results_header() {
        let raw = b"Authentication-Results: mx.example.com; dmarc=pass header.from=example.com\r\n\
                    From: maintainer@example.com\r\n\
                    To: me@example.com\r\n\
                    Subject: single AR header\r\n\
                    \r\n\
                    body";
        let email = parse_raw_bytes(1, raw, "imap.example.com", 1).unwrap();
        assert_eq!(
            email.authentication_results,
            vec!["mx.example.com; dmarc=pass header.from=example.com".to_string()]
        );
    }

    #[test]
    fn parse_raw_bytes_preserves_all_authentication_results_in_document_order() {
        // The general `headers` map keeps only the first occurrence of a header
        // name; Authentication-Results needs every occurrence, in the order an
        // MTA stamps them (topmost = most recently added), to support the
        // "topmost trusted authserv-id wins" attribution gate.
        let raw = b"Authentication-Results: mx.example.com; dmarc=pass header.from=example.com\r\n\
                    Authentication-Results: mx.example.com; dmarc=fail header.from=example.com\r\n\
                    From: maintainer@example.com\r\n\
                    To: me@example.com\r\n\
                    Subject: two AR headers\r\n\
                    \r\n\
                    body";
        let email = parse_raw_bytes(1, raw, "imap.example.com", 1).unwrap();
        assert_eq!(
            email.authentication_results,
            vec![
                "mx.example.com; dmarc=pass header.from=example.com".to_string(),
                "mx.example.com; dmarc=fail header.from=example.com".to_string(),
            ],
            "both occurrences must survive, topmost first"
        );
    }

    #[test]
    fn parse_raw_bytes_no_authentication_results_header_yields_empty_vec() {
        let raw = b"From: maintainer@example.com\r\n\
                    To: me@example.com\r\n\
                    Subject: no auth header\r\n\
                    \r\n\
                    body";
        let email = parse_raw_bytes(1, raw, "imap.example.com", 1).unwrap();
        assert!(email.authentication_results.is_empty());
    }

    #[test]
    fn raw_email_khive_thread_id_header() {
        let mut headers = HashMap::new();
        headers.insert("x-khive-thread-id".to_string(), "some-uuid".to_string());
        let email = RawEmail {
            uid: 1,
            raw_bytes: Vec::new(),
            imap_external_id: "imap:host:1:1".to_string(),
            from_addrs: vec!["a@example.com".to_string()],
            sender_addr: None,
            to: vec![],
            subject: String::new(),
            date: None,
            body_text: None,
            body_html: None,
            headers,
            authentication_results: Vec::new(),
        };
        assert_eq!(email.khive_thread_id(), Some("some-uuid"));
        assert_eq!(email.correlation(), Some("some-uuid"));
    }

    // --- UID progress/paging pure-helper tests (issue #449) ---

    fn minimal_rfc822(from: &str, subject: &str) -> Vec<u8> {
        format!("From: {from}\r\nTo: me@example.com\r\nSubject: {subject}\r\n\r\nbody").into_bytes()
    }

    #[test]
    fn validate_uid_validity_rejects_missing_and_zero() {
        assert!(validate_uid_validity(None).is_err());
        assert!(validate_uid_validity(Some(0)).is_err());
        assert!(validate_uid_validity(Some(1)).is_ok());
    }

    #[test]
    fn uid_page_progress_drains_75_uids_in_50_then_25() {
        // Reversed with duplicates, mirroring async-imap's unordered HashSet result.
        let mut uids: Vec<u32> = (1..=75).rev().collect();
        uids.extend(1..=10);
        let validity = NonZeroU32::new(99).unwrap();
        let progress = ImapProgress::default();

        let page1 = select_uid_page(uids.clone(), 50, validity, progress).unwrap();
        assert_eq!(
            page1.iter().map(|u| u.get()).collect::<Vec<_>>(),
            (1u32..=50).collect::<Vec<_>>(),
            "first page must be exactly 1..=50"
        );

        let progress2 = next_progress(validity, progress, &page1);
        assert_eq!(progress2.last_seen_uid, NonZeroU32::new(50));

        let page2 = select_uid_page(uids.clone(), 50, validity, progress2).unwrap();
        assert_eq!(
            page2.iter().map(|u| u.get()).collect::<Vec<_>>(),
            (51u32..=75).collect::<Vec<_>>(),
            "second page must be exactly 51..=75, no overlap with the first"
        );

        let progress3 = next_progress(validity, progress2, &page2);
        let page3 = select_uid_page(uids, 50, validity, progress3).unwrap();
        assert!(
            page3.is_empty(),
            "third page must be empty; the backlog is fully drained"
        );
    }

    #[test]
    fn uid_page_is_independent_of_input_order_and_deduplicates_before_limit() {
        let validity = NonZeroU32::new(1).unwrap();
        let progress = ImapProgress::default();
        let ascending: Vec<u32> = (1..=10).collect();
        let mut shuffled = ascending.clone();
        shuffled.reverse();
        let mut with_dupes = shuffled.clone();
        with_dupes.extend(shuffled.clone());

        let a = select_uid_page(ascending, 10, validity, progress).unwrap();
        let b = select_uid_page(shuffled, 10, validity, progress).unwrap();
        let c = select_uid_page(with_dupes, 10, validity, progress).unwrap();
        assert_eq!(a, b, "page selection must not depend on input order");
        assert_eq!(a, c, "duplicate UIDs must not consume extra page slots");
    }

    #[test]
    fn uid_page_rejects_zero_uid() {
        let validity = NonZeroU32::new(1).unwrap();
        let result = select_uid_page(vec![0, 1, 2], 10, validity, ImapProgress::default());
        assert!(
            result.is_err(),
            "a protocol-invalid zero UID must reject the whole selection"
        );
    }

    #[test]
    fn same_uidvalidity_query_starts_strictly_above_high_water() {
        let validity = NonZeroU32::new(99).unwrap();
        let progress = ImapProgress {
            uid_validity: Some(validity),
            last_seen_uid: NonZeroU32::new(50),
        };
        assert_eq!(
            uid_search_query(Utc::now(), validity, progress).as_deref(),
            Some("UID 51:*")
        );
    }

    #[test]
    fn uidvalidity_change_uses_since_and_ignores_old_high_water() {
        let old_validity = NonZeroU32::new(99).unwrap();
        let new_validity = NonZeroU32::new(100).unwrap();
        let progress = ImapProgress {
            uid_validity: Some(old_validity),
            last_seen_uid: NonZeroU32::new(50),
        };
        let since = DateTime::parse_from_rfc3339("2026-07-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            uid_search_query(since, new_validity, progress).as_deref(),
            Some("SINCE 01-Jul-2026")
        );

        // The new epoch's selection must not filter by the old epoch's high-water.
        let selected = select_uid_page(vec![3, 1, 2], 50, new_validity, progress).unwrap();
        assert_eq!(
            selected.iter().map(|u| u.get()).collect::<Vec<_>>(),
            vec![1, 2, 3],
            "new epoch selection must retain low UIDs the old epoch's high-water would have excluded"
        );
    }

    #[test]
    fn max_uid_high_water_issues_no_search_for_same_epoch() {
        let validity = NonZeroU32::new(99).unwrap();
        let progress = ImapProgress {
            uid_validity: Some(validity),
            last_seen_uid: NonZeroU32::new(u32::MAX),
        };
        assert_eq!(
            uid_search_query(Utc::now(), validity, progress),
            None,
            "an exhausted epoch (high-water at u32::MAX) must not repeat the search"
        );
    }

    #[test]
    fn next_progress_changed_epoch_empty_selection_resets_high_water_to_none() {
        let old_validity = NonZeroU32::new(99).unwrap();
        let new_validity = NonZeroU32::new(100).unwrap();
        let prior = ImapProgress {
            uid_validity: Some(old_validity),
            last_seen_uid: NonZeroU32::new(50),
        };
        let next = next_progress(new_validity, prior, &[]);
        assert_eq!(
            next,
            ImapProgress {
                uid_validity: Some(new_validity),
                last_seen_uid: None,
            },
            "a UIDVALIDITY change with an empty selection must still adopt the new \
             epoch and reset high-water, not silently keep the old epoch's value"
        );
    }

    #[test]
    fn next_progress_same_epoch_empty_selection_keeps_prior_unchanged() {
        let validity = NonZeroU32::new(99).unwrap();
        let prior = ImapProgress {
            uid_validity: Some(validity),
            last_seen_uid: NonZeroU32::new(50),
        };
        let next = next_progress(validity, prior, &[]);
        assert_eq!(
            next, prior,
            "an empty page under an unchanged epoch must leave the checkpoint \
             byte-identical, avoiding a wasted commit every poll"
        );
    }

    #[test]
    fn select_uid_page_dedup_happens_before_truncate_so_limit_is_not_wasted_on_duplicates() {
        let validity = NonZeroU32::new(1).unwrap();
        let mut uids = vec![1u32; 200];
        uids.extend(2..=40); // 39 more distinct UIDs -> 40 distinct total.
        let selected = select_uid_page(uids, 50, validity, ImapProgress::default()).unwrap();
        assert_eq!(
            selected.iter().map(|u| u.get()).collect::<Vec<_>>(),
            (1u32..=40).collect::<Vec<_>>(),
            "200 duplicate copies of UID 1 must not consume page slots that belong \
             to the 39 genuinely distinct UIDs"
        );
    }

    #[test]
    fn select_uid_page_repeated_overlapping_search_result_yields_only_new_uids() {
        let validity = NonZeroU32::new(1).unwrap();
        let progress = ImapProgress {
            uid_validity: Some(validity),
            last_seen_uid: NonZeroU32::new(10),
        };
        // A broad re-search (e.g. after a retry) that re-includes already-consumed
        // UIDs 1..=10 alongside genuinely new UIDs 11..=15.
        let uids: Vec<u32> = (1..=15).collect();
        let selected = select_uid_page(uids, 50, validity, progress).unwrap();
        assert_eq!(
            selected.iter().map(|u| u.get()).collect::<Vec<_>>(),
            (11u32..=15).collect::<Vec<_>>(),
            "a re-searched page that overlaps already-consumed UIDs must yield only \
             the strictly-new tail"
        );
    }

    #[test]
    fn select_uid_page_out_of_order_uids_with_gaps_selected_in_sorted_order() {
        let validity = NonZeroU32::new(1).unwrap();
        let uids = vec![97, 3, 500, 12, 3, 8, 250];
        let selected = select_uid_page(uids, 50, validity, ImapProgress::default()).unwrap();
        assert_eq!(
            selected.iter().map(|u| u.get()).collect::<Vec<_>>(),
            vec![3, 8, 12, 97, 250, 500],
            "sparse, unordered, duplicated UIDs must sort and dedupe correctly, not \
             just over a contiguous range"
        );
    }

    #[test]
    fn strict_page_orders_fetch_responses_by_selected_uid() {
        let validity = NonZeroU32::new(1).unwrap();
        let selected = vec![
            NonZeroU32::new(1).unwrap(),
            NonZeroU32::new(2).unwrap(),
            NonZeroU32::new(3).unwrap(),
        ];
        // Fetch stream returns entries in reverse order.
        let fetched = vec![
            (Some(3), Some(minimal_rfc822("c@example.com", "three"))),
            (Some(2), Some(minimal_rfc822("b@example.com", "two"))),
            (Some(1), Some(minimal_rfc822("a@example.com", "one"))),
        ];
        let emails = process_selected_page(
            validity,
            &selected,
            fetched,
            &HashSet::new(),
            "imap.example.com",
        )
        .unwrap();
        let uids: Vec<u32> = emails
            .iter()
            .map(|m| match m {
                SelectedMessage::Email(e) => e.uid,
                SelectedMessage::Malformed { uid, .. } => *uid,
            })
            .collect();
        assert_eq!(
            uids,
            vec![1, 2, 3],
            "output must follow selected_uids order, not fetch response order"
        );
    }

    #[test]
    fn size_preflight_skips_oversized_body_and_keeps_later_messages() {
        let validity = NonZeroU32::new(7).unwrap();
        let selected = (1..=3)
            .map(|uid| NonZeroU32::new(uid).unwrap())
            .collect::<Vec<_>>();
        let plan = plan_size_page(
            &selected,
            vec![
                (Some(3), Some(80)),
                (Some(2), Some(201)),
                (Some(1), Some(80)),
            ],
            200,
            300,
        )
        .unwrap();
        assert_eq!(plan.selected, selected);
        let body_fetch_uids = plan
            .selected
            .iter()
            .filter(|uid| !plan.oversized.contains(&uid.get()))
            .map(|uid| uid.get())
            .collect::<Vec<_>>();
        assert_eq!(body_fetch_uids, vec![1, 3]);

        let fetched = body_fetch_uids
            .into_iter()
            .map(|uid| {
                (
                    Some(uid),
                    Some(minimal_rfc822("sender@example.com", "valid")),
                )
            })
            .collect();
        let messages = process_selected_page(
            validity,
            &plan.selected,
            fetched,
            &plan.oversized,
            "imap.example.com",
        )
        .unwrap();
        assert!(matches!(&messages[0], SelectedMessage::Email(email) if email.uid == 1));
        assert!(matches!(
            &messages[1],
            SelectedMessage::Malformed {
                uid: 2,
                imap_external_id,
                reason: MalformedReason::TooLarge,
                raw_bytes: None,
            } if imap_external_id == "imap:imap.example.com:7:2"
        ));
        assert!(matches!(&messages[2], SelectedMessage::Email(email) if email.uid == 3));
        assert_eq!(
            next_progress(validity, ImapProgress::default(), &plan.selected).last_seen_uid,
            NonZeroU32::new(3),
        );
    }

    #[test]
    fn page_byte_budget_defers_a_uid_until_the_next_page() {
        let validity = NonZeroU32::new(7).unwrap();
        let selected = (1..=3)
            .map(|uid| NonZeroU32::new(uid).unwrap())
            .collect::<Vec<_>>();
        let sizes = vec![
            (Some(1), Some(80)),
            (Some(2), Some(80)),
            (Some(3), Some(80)),
        ];
        let first = plan_size_page(&selected, sizes.clone(), 100, 150).unwrap();
        assert_eq!(first.selected.as_slice(), &selected[..1]);
        let progress = next_progress(validity, ImapProgress::default(), &first.selected);
        assert_eq!(progress.last_seen_uid, NonZeroU32::new(1));

        let remaining = select_uid_page(vec![1, 2, 3], 3, validity, progress).unwrap();
        let second = plan_size_page(&remaining, sizes, 100, 150).unwrap();
        assert_eq!(second.selected.as_slice(), &remaining[..1]);
        assert_eq!(second.selected[0].get(), 2);
    }

    #[test]
    fn strict_page_missing_body_quarantines_without_failing_page() {
        // UID 2 is present in the response but carries no RFC822 body -- must
        // get a durable Malformed disposition, not fail the whole page
        // (khive #449 High fix: a permanently bodyless message must not
        // starve every later UID).
        let validity = NonZeroU32::new(1).unwrap();
        let selected = vec![NonZeroU32::new(1).unwrap(), NonZeroU32::new(2).unwrap()];
        let missing_body = vec![
            (Some(1), Some(minimal_rfc822("a@example.com", "one"))),
            (Some(2), None),
        ];
        let result =
            process_selected_page(validity, &selected, missing_body, &HashSet::new(), "h").unwrap();
        assert_eq!(result.len(), 2, "both selected UIDs must get a disposition");
        assert!(
            matches!(&result[0], SelectedMessage::Email(e) if e.uid == 1),
            "UID 1 must parse normally"
        );
        assert!(
            matches!(
                &result[1],
                SelectedMessage::Malformed {
                    uid: 2,
                    reason: MalformedReason::MissingBody,
                    ..
                }
            ),
            "UID 2 must be quarantined as missing-body, not dropped or erroring"
        );
    }

    #[test]
    fn strict_page_absent_uid_still_errors() {
        // UID 2 never appears in the fetch response at all -- a genuine
        // protocol gap (distinct from a malformed body), so the whole page
        // still fails; a self-healing retry is safe because an expunged
        // message will not be re-selected next poll.
        let validity = NonZeroU32::new(1).unwrap();
        let selected = vec![NonZeroU32::new(1).unwrap(), NonZeroU32::new(2).unwrap()];
        let missing_uid = vec![(Some(1), Some(minimal_rfc822("a@example.com", "one")))];
        assert!(
            process_selected_page(validity, &selected, missing_uid, &HashSet::new(), "h").is_err(),
            "a selected UID absent from the fetch response must fail the whole page"
        );
    }

    #[test]
    fn strict_page_parse_failure_quarantines_without_failing_page() {
        let validity = NonZeroU32::new(1).unwrap();
        let selected = vec![NonZeroU32::new(1).unwrap()];
        // Empty body — mail_parser returns None ("if no headers are found
        // None is returned").
        let fetched = vec![(Some(1), Some(Vec::new()))];
        let result =
            process_selected_page(validity, &selected, fetched, &HashSet::new(), "h").unwrap();
        assert_eq!(result.len(), 1);
        assert!(
            matches!(
                &result[0],
                SelectedMessage::Malformed {
                    uid: 1,
                    reason: MalformedReason::ParseFailure,
                    raw_bytes: Some(bytes),
                    ..
                } if bytes.is_empty()
            ),
            "malformed selected RFC822 bytes must remain available for replay while the page \
             advances to quarantine"
        );
    }

    #[test]
    fn strict_page_ignores_unrequested_fetch_response() {
        let validity = NonZeroU32::new(1).unwrap();
        let selected = vec![NonZeroU32::new(1).unwrap()];
        let fetched = vec![
            (Some(1), Some(minimal_rfc822("a@example.com", "one"))),
            // UID 99 was never selected; a stray response for it must be ignored,
            // not treated as part of the page.
            (Some(99), Some(minimal_rfc822("stray@example.com", "stray"))),
        ];
        let emails =
            process_selected_page(validity, &selected, fetched, &HashSet::new(), "h").unwrap();
        assert_eq!(emails.len(), 1);
        assert!(matches!(&emails[0], SelectedMessage::Email(e) if e.uid == 1));
    }

    #[tokio::test]
    async fn mock_imap_backlog_drains_across_fetch_since_calls() {
        // Simulates async-imap search always returning the full 75-message
        // backlog (as it would every 5s until the SINCE window advances) --
        // ImapFetcher's legacy_progress cursor must still drain it as
        // 50, then 25, then 0 across repeated standalone calls.
        struct BacklogMockImap {
            validity: NonZeroU32,
            all_uids: Vec<u32>,
        }

        #[async_trait]
        impl ImapConnector for BacklogMockImap {
            async fn fetch_page(
                &self,
                _since: DateTime<Utc>,
                limit: usize,
                progress: ImapProgress,
            ) -> Result<ImapFetchPage, ChannelError> {
                let selected =
                    select_uid_page(self.all_uids.clone(), limit, self.validity, progress)?;
                let fetched: Vec<(Option<u32>, Option<Vec<u8>>)> = selected
                    .iter()
                    .map(|u| {
                        (
                            Some(u.get()),
                            Some(minimal_rfc822("sender@example.com", "backlog")),
                        )
                    })
                    .collect();
                let emails = process_selected_page(
                    self.validity,
                    &selected,
                    fetched,
                    &HashSet::new(),
                    "mail.example.com",
                )?;
                let next = next_progress(self.validity, progress, &selected);
                Ok(ImapFetchPage {
                    emails,
                    next_progress: next,
                    interruption: None,
                })
            }
        }

        let mut all_uids: Vec<u32> = (1..=75).rev().collect();
        all_uids.extend(1..=5); // duplicates, mirroring HashSet noise

        let fetcher = ImapFetcher::with_connector(BacklogMockImap {
            validity: NonZeroU32::new(42).unwrap(),
            all_uids,
        });

        let page1 = fetcher.fetch_since(Utc::now(), 50).await.unwrap();
        assert_eq!(page1.len(), 50);
        let page2 = fetcher.fetch_since(Utc::now(), 50).await.unwrap();
        assert_eq!(page2.len(), 25);
        let page3 = fetcher.fetch_since(Utc::now(), 50).await.unwrap();
        assert!(
            page3.is_empty(),
            "backlog must be fully drained after two pages"
        );
    }

    #[test]
    fn one_poison_uid_does_not_starve_51_later_valid_uids_and_cursor_passes_it() {
        // khive #449 High regression: a single permanently malformed UID
        // (here, UID 1: an empty body mail_parser cannot parse) followed by
        // 50 valid messages. All 50 valid ones must parse; the poison UID
        // must get a durable quarantine disposition (not silently dropped,
        // not failing the page); and the candidate high-water must advance
        // past the poison UID along with everything else, so the next poll
        // never re-selects it.
        let validity = NonZeroU32::new(1).unwrap();
        let selected: Vec<NonZeroU32> = (1u32..=51).map(|u| NonZeroU32::new(u).unwrap()).collect();

        let mut fetched: Vec<(Option<u32>, Option<Vec<u8>>)> = vec![(Some(1), Some(Vec::new()))];
        fetched.extend(
            (2u32..=51).map(|u| (Some(u), Some(minimal_rfc822("sender@example.com", "valid")))),
        );

        let result =
            process_selected_page(validity, &selected, fetched, &HashSet::new(), "h").unwrap();
        assert_eq!(result.len(), 51, "every selected UID gets a disposition");

        assert!(
            matches!(
                &result[0],
                SelectedMessage::Malformed {
                    uid: 1,
                    reason: MalformedReason::ParseFailure,
                    ..
                }
            ),
            "the poison UID must carry a quarantine record, not be dropped"
        );
        let valid_uids: Vec<u32> = result[1..]
            .iter()
            .map(|m| match m {
                SelectedMessage::Email(e) => e.uid,
                SelectedMessage::Malformed { uid, .. } => *uid,
            })
            .collect();
        assert_eq!(
            valid_uids,
            (2u32..=51).collect::<Vec<_>>(),
            "all 50 valid messages after the poison UID must still ingest"
        );

        let next = next_progress(validity, ImapProgress::default(), &selected);
        assert_eq!(
            next.last_seen_uid,
            NonZeroU32::new(51),
            "the checkpoint candidate must advance past the poison UID, not stall on it"
        );
    }

    #[test]
    fn raw_email_in_reply_to_fallback() {
        let mut headers = HashMap::new();
        headers.insert("in-reply-to".to_string(), "<orig@example.com>".to_string());
        let email = RawEmail {
            uid: 2,
            raw_bytes: Vec::new(),
            imap_external_id: "imap:host:1:2".to_string(),
            from_addrs: vec!["b@example.com".to_string()],
            sender_addr: None,
            to: vec![],
            subject: String::new(),
            date: None,
            body_text: Some("reply body".to_string()),
            body_html: None,
            headers,
            authentication_results: Vec::new(),
        };
        assert_eq!(email.in_reply_to(), Some("<orig@example.com>"));
        assert_eq!(email.correlation(), Some("<orig@example.com>"));
        assert_eq!(email.best_body(), "reply body");
    }
    // Drive both endpoints in this task so paused time advances only where the
    // test requests it. Dropping a run closes both endpoints; no task is detached.
    enum WireStep {
        Read(String),
        Reply(String),
        Bytes(Vec<u8>),
        Mark(&'static str),
        Delay(u64),
        Eof,
        Stall,
    }

    type WireTrace = Arc<std::sync::Mutex<Vec<String>>>;

    async fn protocol_peer(
        io: tokio::io::DuplexStream,
        steps: Vec<WireStep>,
        trace: WireTrace,
    ) -> Result<(), String> {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
        let mut io = tokio::io::BufReader::new(io);
        let mut tag = String::new();
        for step in steps {
            match step {
                WireStep::Read(expected) => {
                    let mut line = String::new();
                    io.read_line(&mut line).await.map_err(|e| e.to_string())?;
                    let (actual_tag, command) = line
                        .trim_end_matches("\r\n")
                        .split_once(' ')
                        .ok_or_else(|| format!("missing command: {line:?}"))?;
                    if command != expected {
                        return Err(format!("expected {expected:?}, received {command:?}"));
                    }
                    tag = actual_tag.to_owned();
                    trace.lock().unwrap().push(format!("command:{command}"));
                }
                WireStep::Reply(text) => {
                    io.get_mut()
                        .write_all(text.replace("$TAG", &tag).as_bytes())
                        .await
                        .map_err(|e| e.to_string())?;
                    io.get_mut().flush().await.map_err(|e| e.to_string())?;
                }
                WireStep::Bytes(bytes) => {
                    io.get_mut()
                        .write_all(&bytes)
                        .await
                        .map_err(|e| e.to_string())?;
                    io.get_mut().flush().await.map_err(|e| e.to_string())?;
                }
                WireStep::Mark(stage) => trace.lock().unwrap().push(stage.into()),
                WireStep::Delay(seconds) => tokio::time::sleep(Duration::from_secs(seconds)).await,
                WireStep::Eof => {
                    let mut byte = [0];
                    let count = io.read(&mut byte).await.map_err(|e| e.to_string())?;
                    if count != 0 {
                        return Err("expected the timed-out session to close".into());
                    }
                    trace.lock().unwrap().push("peer-eof".into());
                }
                WireStep::Stall => std::future::pending::<()>().await,
            }
        }
        Ok(())
    }

    async fn protocol_connect(
        io: tokio::io::DuplexStream,
        polls: Arc<std::sync::atomic::AtomicUsize>,
    ) -> Result<
        async_imap::Session<tokio_util::compat::Compat<tokio::io::DuplexStream>>,
        ChannelError,
    > {
        polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut client = async_imap::Client::new(io.compat());
        client
            .read_response()
            .await
            .ok_or_else(|| ChannelError::Transport("test greeting absent".into()))?
            .map_err(|e| ChannelError::Transport(format!("test greeting: {e}")))?;
        client
            .login("reader", "secret")
            .await
            .map_err(|(e, _)| ChannelError::Auth(format!("test LOGIN: {e}")))
    }

    type WireResult<T> = (
        Option<Result<T, ChannelError>>,
        Option<Result<(), String>>,
        Vec<String>,
    );

    struct WireRun<'a, T> {
        client: std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, ChannelError>> + 'a>>,
        peer: std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + 'a>>,
        result: Option<Result<T, ChannelError>>,
        peer_result: Option<Result<(), String>>,
        trace: WireTrace,
    }

    impl<'a, T> WireRun<'a, T> {
        fn new(
            client: impl std::future::Future<Output = Result<T, ChannelError>> + 'a,
            peer: impl std::future::Future<Output = Result<(), String>> + 'a,
            trace: WireTrace,
        ) -> Self {
            Self {
                client: Box::pin(client),
                peer: Box::pin(peer),
                result: None,
                peer_result: None,
                trace,
            }
        }

        async fn tick(&mut self) {
            std::future::poll_fn(|cx| {
                if self.result.is_none() {
                    if let std::task::Poll::Ready(result) =
                        std::future::Future::poll(self.client.as_mut(), cx)
                    {
                        self.result = Some(result);
                    }
                }
                if self.peer_result.is_none() {
                    if let std::task::Poll::Ready(result) =
                        std::future::Future::poll(self.peer.as_mut(), cx)
                    {
                        self.peer_result = Some(result);
                    }
                }
                std::task::Poll::Ready(())
            })
            .await;
            tokio::task::yield_now().await;
        }

        async fn pump(&mut self) {
            for _ in 0..512 {
                self.tick().await;
            }
        }

        async fn reach(&mut self, stage: &str) {
            let wall_start = std::time::Instant::now();
            for _ in 0..16_384 {
                self.tick().await;
                if self.trace.lock().unwrap().iter().any(|s| s == stage) {
                    // Register the current command's timer before advancing time.
                    self.pump().await;
                    return;
                }
                assert!(self.result.is_none(), "client completed before {stage}");
                assert!(
                    self.peer_result.is_none(),
                    "peer completed before {stage}: {:?}",
                    self.peer_result
                );
                assert!(
                    wall_start.elapsed() < Duration::from_secs(10),
                    "protocol setup watchdog: {stage}"
                );
            }
            panic!("protocol setup did not reach {stage}");
        }

        async fn advance(&mut self, seconds: u64) {
            tokio::time::advance(Duration::from_secs(seconds)).await;
            self.pump().await;
        }

        fn finish(self) -> WireResult<T> {
            let Self {
                client,
                peer,
                result,
                peer_result,
                trace,
            } = self;
            drop(client);
            drop(peer);
            let trace = trace.lock().unwrap().clone();
            (result, peer_result, trace)
        }
    }

    fn wire_since() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2024-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn wire_live(max_message: usize, max_page: usize) -> LiveImap {
        LiveImap::new(
            "mail.example",
            993,
            "reader",
            "secret",
            max_message,
            max_page,
        )
    }

    fn wire_auth() -> Vec<WireStep> {
        vec![
            WireStep::Reply("* OK test IMAP ready\r\n".into()),
            WireStep::Read("LOGIN \"reader\" \"secret\"".into()),
            WireStep::Reply("$TAG OK logged in\r\n".into()),
        ]
    }

    fn wire_examine(steps: &mut Vec<WireStep>) {
        steps.extend([
            WireStep::Read("EXAMINE \"INBOX\"".into()),
            WireStep::Reply("* 3 EXISTS\r\n* OK [UIDVALIDITY 41] stable epoch\r\n$TAG OK [READ-ONLY] selected\r\n".into()),
        ]);
    }

    fn wire_search(steps: &mut Vec<WireStep>, query: &str, uids: &str) {
        steps.extend([
            WireStep::Read(format!("UID SEARCH {query}")),
            WireStep::Reply(format!("* SEARCH {uids}\r\n$TAG OK search complete\r\n")),
        ]);
    }

    fn wire_sizes(steps: &mut Vec<WireStep>, uids: &str, sizes: &[(u32, usize)]) {
        steps.push(WireStep::Read(format!("UID FETCH {uids} RFC822.SIZE")));
        for &(uid, size) in sizes {
            steps.push(WireStep::Reply(format!(
                "* 1 FETCH (UID {uid} RFC822.SIZE {size})\r\n"
            )));
        }
        steps.push(WireStep::Reply("$TAG OK sizes complete\r\n".into()));
    }

    fn wire_body_start(steps: &mut Vec<WireStep>, uid: u32, allowed: usize) {
        steps.push(WireStep::Read(format!(
            "UID FETCH {uid} BODY.PEEK[]<0.{}>",
            allowed + 1
        )));
    }

    fn wire_body_reply(steps: &mut Vec<WireStep>, uid: u32, raw: &[u8]) {
        steps.push(WireStep::Reply(format!(
            "* 1 FETCH (UID {uid} BODY[] {{{}}}\r\n",
            raw.len()
        )));
        steps.push(WireStep::Bytes(raw.to_vec()));
        steps.push(WireStep::Reply(")\r\n$TAG OK body complete\r\n".into()));
    }

    fn wire_logout(steps: &mut Vec<WireStep>) {
        steps.extend([
            WireStep::Read("LOGOUT".into()),
            WireStep::Reply("$TAG OK bye\r\n".into()),
        ]);
    }

    fn wire_page<'a>(
        live: &'a LiveImap,
        steps: Vec<WireStep>,
        progress: ImapProgress,
        limit: usize,
        capacity: usize,
        polls: Arc<std::sync::atomic::AtomicUsize>,
    ) -> WireRun<'a, ImapFetchPage> {
        let (client, peer) = tokio::io::duplex(capacity);
        let trace = Arc::new(std::sync::Mutex::new(Vec::new()));
        WireRun::new(
            live.fetch_page_with_connection(
                wire_since(),
                limit,
                progress,
                protocol_connect(client, polls),
            ),
            protocol_peer(peer, steps, trace.clone()),
            trace,
        )
    }

    fn wire_ok<T>(run: WireRun<'_, T>) -> T {
        let (result, peer, _) = run.finish();
        let value = match result {
            Some(Ok(value)) => value,
            Some(Err(error)) => panic!("expected complete protocol result, got {error}"),
            None => panic!("expected complete protocol result, still pending"),
        };
        assert_eq!(
            peer,
            Some(Ok(())),
            "healthy peer must finish its complete transcript"
        );
        value
    }

    fn wire_timeout<T>(run: WireRun<'_, T>, expected: &str) {
        let (result, peer, _) = run.finish();
        match result {
            Some(Err(error)) => {
                assert!(crate::backoff::is_backoff_eligible(&error));
                assert!(
                    matches!(&error, ChannelError::Transport(message) if message == expected),
                    "{error}"
                );
            }
            Some(Ok(_)) => panic!("expected command timeout, received a successful partial page"),
            None => panic!("expected command timeout after its elapsed budget, still pending"),
        }
        assert!(
            peer.is_none(),
            "stalling peer unexpectedly completed: {peer:?}"
        );
    }

    fn assert_wire_email(message: &SelectedMessage, uid: u32, raw: &[u8]) {
        match message {
            SelectedMessage::Email(email) => {
                assert_eq!(email.uid, uid);
                assert_eq!(email.raw_bytes, raw);
                assert_eq!(
                    email.imap_external_id,
                    format!("imap:mail.example:41:{uid}")
                );
            }
            SelectedMessage::Malformed { reason, .. } => {
                panic!("expected parsed email, got {reason}")
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn imap_commands_time_out_after_authentication() {
        let live = wire_live(4096, 8192);
        // The positive transcript validates the actual greeting, LOGIN, EXAMINE,
        // SEARCH and tagged completion grammar before the refusal cases.
        let mut healthy = wire_auth();
        wire_examine(&mut healthy);
        wire_search(&mut healthy, "SINCE 01-Jan-2024", "");
        wire_logout(&mut healthy);
        let mut run = wire_page(
            &live,
            healthy,
            ImapProgress::default(),
            10,
            8192,
            Arc::default(),
        );
        run.pump().await;
        assert!(wire_ok(run).emails.is_empty());

        for (phase, blocked_write) in [("examine", false), ("search", false), ("examine", true)] {
            let mut steps = wire_auth();
            if phase == "search" {
                wire_examine(&mut steps);
            }
            if !blocked_write {
                steps.push(WireStep::Read(if phase == "search" {
                    "UID SEARCH SINCE 01-Jan-2024".into()
                } else {
                    "EXAMINE \"INBOX\"".into()
                }));
            }
            steps.extend([WireStep::Mark("waiting"), WireStep::Stall]);
            let mut run = wire_page(
                &live,
                steps,
                ImapProgress::default(),
                10,
                if blocked_write { 1 } else { 8192 },
                Arc::default(),
            );
            run.reach("waiting").await;
            run.advance(14).await;
            assert!(
                run.result.is_none(),
                "command must remain pending before 15 seconds"
            );
            run.advance(2).await;
            wire_timeout(
                run,
                if phase == "search" {
                    "IMAP UID SEARCH timed out (15s)"
                } else {
                    "IMAP EXAMINE INBOX timed out (15s)"
                },
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn imap_size_fetch_deadline_covers_stream_and_tag() {
        let live = wire_live(4096, 8192);
        for send_row in [false, true] {
            let mut steps = wire_auth();
            wire_examine(&mut steps);
            wire_search(&mut steps, "SINCE 01-Jan-2024", "7");
            steps.push(WireStep::Read("UID FETCH 7 RFC822.SIZE".into()));
            if send_row {
                steps.push(WireStep::Reply(
                    "* 1 FETCH (UID 7 RFC822.SIZE 80)\r\n".into(),
                ));
            }
            steps.extend([WireStep::Mark("size-waiting"), WireStep::Stall]);
            let mut run = wire_page(
                &live,
                steps,
                ImapProgress::default(),
                10,
                8192,
                Arc::default(),
            );
            run.reach("size-waiting").await;
            run.advance(14).await;
            assert!(run.result.is_none());
            run.advance(2).await;
            wire_timeout(run, "IMAP UID FETCH size timed out (15s)");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn imap_body_fetch_deadline_covers_literal_and_tag() {
        for (size, seconds) in [
            (0, 15),
            (1, 16),
            (524_287, 16),
            (524_288, 16),
            (524_289, 17),
            (1_048_576, 17),
            (26_214_400, 65),
            (u32::MAX, 8207),
        ] {
            assert_eq!(body_fetch_timeout(size), Duration::from_secs(seconds));
        }
        let live = wire_live(2 * 1024 * 1024, 4 * 1024 * 1024);
        let mut large = minimal_rfc822("sender@example.com", "scaled body");
        large.resize(1024 * 1024, b'x');
        // Truthful size and literal: the 16-second successful transfer is later
        // than the fixed command budget and earlier than its 17-second budget.
        for delivered in [true, false] {
            let mut steps = wire_auth();
            wire_examine(&mut steps);
            wire_search(&mut steps, "SINCE 01-Jan-2024", "7");
            wire_sizes(&mut steps, "7", &[(7, large.len())]);
            wire_body_start(&mut steps, 7, 2 * 1024 * 1024);
            steps.push(WireStep::Mark("large-body"));
            if delivered {
                steps.push(WireStep::Delay(16));
                wire_body_reply(&mut steps, 7, &large);
                wire_logout(&mut steps);
            } else {
                steps.push(WireStep::Stall);
            }
            let mut run = wire_page(
                &live,
                steps,
                ImapProgress::default(),
                10,
                8192,
                Arc::default(),
            );
            run.reach("large-body").await;
            run.advance(14).await;
            assert!(run.result.is_none());
            run.advance(2).await;
            if delivered {
                let page = wire_ok(run);
                assert_eq!(page.emails.len(), 1);
                assert_wire_email(&page.emails[0], 7, &large);
                assert_eq!(
                    page.next_progress,
                    ImapProgress {
                        uid_validity: NonZeroU32::new(41),
                        last_seen_uid: NonZeroU32::new(7)
                    }
                );
            } else {
                assert!(
                    run.result.is_none(),
                    "same-size body remains pending before 17 seconds"
                );
                run.advance(2).await;
                wire_timeout(
                    run,
                    "IMAP UID FETCH body timed out (17s) for UID 7 (UIDVALIDITY 41)",
                );
            }
        }

        let raw = minimal_rfc822("sender@example.com", "small body");
        for shape in ["partial-literal", "missing-tag"] {
            let mut steps = wire_auth();
            wire_examine(&mut steps);
            wire_search(&mut steps, "SINCE 01-Jan-2024", "7");
            wire_sizes(&mut steps, "7", &[(7, raw.len())]);
            wire_body_start(&mut steps, 7, 2 * 1024 * 1024);
            steps.push(WireStep::Reply(format!(
                "* 1 FETCH (UID 7 BODY[] {{{}}}\r\n",
                raw.len()
            )));
            if shape == "partial-literal" {
                steps.push(WireStep::Bytes(raw[..raw.len() / 2].to_vec()));
            } else {
                steps.push(WireStep::Bytes(raw.clone()));
                steps.push(WireStep::Reply(")\r\n".into()));
            }
            steps.extend([WireStep::Mark("body-waiting"), WireStep::Stall]);
            let mut run = wire_page(
                &live,
                steps,
                ImapProgress::default(),
                10,
                8192,
                Arc::default(),
            );
            run.reach("body-waiting").await;
            run.advance(15).await;
            assert!(run.result.is_none());
            run.advance(2).await;
            wire_timeout(
                run,
                "IMAP UID FETCH body timed out (16s) for UID 7 (UIDVALIDITY 41)",
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn imap_body_timeout_returns_settled_prefix_and_retries_from_its_checkpoint() {
        use crate::channel::EmailChannel;
        use crate::config::{EmailAuth, EmailChannelConfig, TrustAnchor};
        use crate::connector::{smtp::SmtpSender, MailAddress};
        use khive_channel::Channel;

        let live = wire_live(4096, 8192);
        let mut raw =
            b"Authentication-Results: mx.example.com; dmarc=pass header.from=example.com\r\n"
                .to_vec();
        raw.extend(minimal_rfc822("sender@example.com", "ordinary body"));
        let mut steps = wire_auth();
        wire_examine(&mut steps);
        wire_search(&mut steps, "SINCE 01-Jan-2024", "10 8 9 7");
        wire_sizes(
            &mut steps,
            "7,8,9,10",
            &[(7, raw.len()), (8, 4097), (9, raw.len()), (10, raw.len())],
        );
        wire_body_start(&mut steps, 7, 4096);
        wire_body_reply(&mut steps, 7, &raw);
        wire_body_start(&mut steps, 9, 4096);
        steps.push(WireStep::Reply(format!(
            "* 1 FETCH (UID 9 BODY[] {{{}}}\r\n",
            raw.len()
        )));
        steps.push(WireStep::Bytes(raw.clone()));
        steps.push(WireStep::Reply(")\r\n".into()));
        // The body alone is insufficient. With no tagged completion, there
        // must be no later FETCH or LOGOUT on this session.
        steps.extend([WireStep::Mark("missing-tag"), WireStep::Eof]);
        let (client, peer) = tokio::io::duplex(8192);
        let config = EmailChannelConfig {
            smtp_host: "mail.example".into(),
            smtp_port: 587,
            imap_host: "mail.example".into(),
            imap_port: 993,
            imap_max_message_bytes: 4096,
            imap_max_page_bytes: 8192,
            username: "reader".into(),
            mailbox: "reader@example.com".into(),
            auth: EmailAuth::Basic {
                password: "fixture".into(),
            },
            maintainer_addresses: vec![MailAddress::parse("sender@example.com").unwrap()],
            trust_anchor: TrustAnchor::AuthservId("mx.example.com".into()),
            quarantine_store: true,
            trust_exchange_internal: false,
            quarantine_max_retained: 0,
        };
        let channel = EmailChannel::with_connectors(
            config,
            SmtpSender::new("mail.example", 587, "reader", "fixture"),
            ImapFetcher::with_connector(WireConnector {
                live: wire_live(4096, 8192),
                connections: std::sync::Mutex::new([client].into_iter().collect()),
                polls: Arc::default(),
            }),
        );
        let trace = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut run = WireRun::new(
            channel.poll_page_with_interruption(wire_since(), None),
            protocol_peer(peer, steps, trace.clone()),
            trace,
        );
        run.reach("missing-tag").await;
        run.advance(17).await;
        let (result, peer, _) = run.finish();
        assert_eq!(peer, Some(Ok(())));
        let prefix = result
            .expect("IMAP attempt settled")
            .expect("checkpointed IMAP poll retains settled prefix");
        let error = prefix
            .interruption
            .expect("prefix still reports the timeout");
        assert!(crate::backoff::is_backoff_eligible(&error));
        assert!(matches!(
            error,
            ChannelError::Transport(message) if message == "IMAP UID FETCH body timed out (16s) for UID 9 (UIDVALIDITY 41)"
        ));
        let checkpoint = prefix.page.next_checkpoint.expect("UID 8 was settled");
        assert_eq!(checkpoint.generation, 41);
        assert_eq!(checkpoint.high_water, Some(8));
        let progress = ImapProgress {
            uid_validity: NonZeroU32::new(checkpoint.generation.try_into().unwrap()),
            last_seen_uid: checkpoint
                .high_water
                .and_then(|uid| NonZeroU32::new(uid.try_into().unwrap())),
        };
        let [ordinary, oversized] = prefix.page.envelopes.as_slice() else {
            panic!("UIDs 7 and 8 must both be settled");
        };
        assert_eq!(
            ordinary.external_id.as_deref(),
            Some("imap:mail.example:reader@example.com:41:7")
        );
        assert_eq!(ordinary.from, "email:sender@example.com");
        assert!(!ordinary.metadata.contains_key("quarantined"));
        assert_eq!(ordinary.quarantine_replay.as_ref().unwrap().bytes, raw);
        assert_eq!(
            oversized.external_id.as_deref(),
            Some("imap:mail.example:reader@example.com:41:8")
        );
        assert_eq!(oversized.metadata["quarantine_reason"], "too-large");
        assert!(oversized
            .quarantine_replay
            .as_ref()
            .unwrap()
            .bytes
            .is_empty());

        let mut blocked = wire_auth();
        wire_examine(&mut blocked);
        wire_search(&mut blocked, "UID 9:*", "9 10");
        wire_sizes(&mut blocked, "9,10", &[(9, raw.len()), (10, raw.len())]);
        wire_body_start(&mut blocked, 9, 4096);
        blocked.extend([WireStep::Mark("still-blocked"), WireStep::Stall]);
        let mut run = wire_page(&live, blocked, progress, 10, 8192, Arc::default());
        run.reach("still-blocked").await;
        run.advance(17).await;
        wire_timeout(
            run,
            "IMAP UID FETCH body timed out (16s) for UID 9 (UIDVALIDITY 41)",
        );

        let mut retry = wire_auth();
        wire_examine(&mut retry);
        wire_search(&mut retry, "UID 9:*", "9 10");
        wire_sizes(&mut retry, "9,10", &[(9, raw.len()), (10, raw.len())]);
        for uid in [9, 10] {
            wire_body_start(&mut retry, uid, 4096);
            wire_body_reply(&mut retry, uid, &raw);
        }
        wire_logout(&mut retry);
        let mut run = wire_page(&live, retry, progress, 10, 8192, Arc::default());
        run.pump().await;
        let page = wire_ok(run);
        assert!(page.interruption.is_none());
        assert_eq!(page.next_progress.last_seen_uid, NonZeroU32::new(10));
        assert_eq!(page.emails.len(), 2);
        assert_wire_email(&page.emails[0], 9, &raw);
        assert_wire_email(&page.emails[1], 10, &raw);
    }

    #[tokio::test(start_paused = true)]
    async fn imap_body_timeout_on_changed_epoch_returns_no_checkpoint_without_prefix() {
        let live = wire_live(4096, 8192);
        let raw = minimal_rfc822("sender@example.com", "ordinary body");
        let prior = ImapProgress {
            uid_validity: NonZeroU32::new(40),
            last_seen_uid: NonZeroU32::new(100),
        };
        let mut steps = wire_auth();
        wire_examine(&mut steps);
        wire_search(&mut steps, "SINCE 01-Jan-2024", "7");
        wire_sizes(&mut steps, "7", &[(7, raw.len())]);
        wire_body_start(&mut steps, 7, 4096);
        steps.extend([WireStep::Mark("timeout-before-progress"), WireStep::Stall]);
        let mut run = wire_page(&live, steps, prior, 10, 8192, Arc::default());
        run.reach("timeout-before-progress").await;
        run.advance(17).await;
        wire_timeout(
            run,
            "IMAP UID FETCH body timed out (16s) for UID 7 (UIDVALIDITY 41)",
        );
    }

    #[tokio::test(start_paused = true)]
    async fn imap_fetch_deadline_is_elapsed_and_resets_per_command() {
        let live = wire_live(4096, 8192);
        let raw = minimal_rfc822("sender@example.com", "elapsed");
        for body in [false, true] {
            let mut steps = wire_auth();
            wire_examine(&mut steps);
            wire_search(&mut steps, "SINCE 01-Jan-2024", "7");
            if body {
                wire_sizes(&mut steps, "7", &[(7, raw.len())]);
                wire_body_start(&mut steps, 7, 4096);
            } else {
                steps.push(WireStep::Read("UID FETCH 7 RFC822.SIZE".into()));
            }
            steps.extend([WireStep::Mark("elapsed-start"), WireStep::Delay(10)]);
            if body {
                steps.push(WireStep::Reply(format!(
                    "* 1 FETCH (UID 7 BODY[] {{{}}}\r\n",
                    raw.len()
                )));
                steps.push(WireStep::Bytes(raw.clone()));
                steps.push(WireStep::Reply(")\r\n".into()));
            } else {
                steps.push(WireStep::Reply(format!(
                    "* 1 FETCH (UID 7 RFC822.SIZE {})\r\n",
                    raw.len()
                )));
            }
            steps.extend([WireStep::Mark("elapsed-activity"), WireStep::Stall]);
            let mut run = wire_page(
                &live,
                steps,
                ImapProgress::default(),
                10,
                8192,
                Arc::default(),
            );
            run.reach("elapsed-start").await;
            run.advance(10).await;
            run.reach("elapsed-activity").await;
            assert!(run.result.is_none());
            run.advance(if body { 7 } else { 6 }).await;
            wire_timeout(
                run,
                if body {
                    "IMAP UID FETCH body timed out (16s) for UID 7 (UIDVALIDITY 41)"
                } else {
                    "IMAP UID FETCH size timed out (15s)"
                },
            );
        }

        let mut steps = wire_auth();
        wire_examine(&mut steps);
        wire_search(&mut steps, "SINCE 01-Jan-2024", "8 7");
        wire_sizes(&mut steps, "7,8", &[(8, raw.len()), (7, raw.len())]);
        for (uid, marker) in [(7, "first-body"), (8, "second-body")] {
            wire_body_start(&mut steps, uid, 4096);
            steps.extend([WireStep::Mark(marker), WireStep::Delay(10)]);
            wire_body_reply(&mut steps, uid, &raw);
        }
        wire_logout(&mut steps);
        let mut run = wire_page(
            &live,
            steps,
            ImapProgress::default(),
            10,
            8192,
            Arc::default(),
        );
        run.reach("first-body").await;
        run.advance(10).await;
        run.reach("second-body").await;
        assert!(run.result.is_none());
        run.advance(10).await;
        let page = wire_ok(run);
        assert_eq!(page.emails.len(), 2);
        assert_wire_email(&page.emails[0], 7, &raw);
        assert_wire_email(&page.emails[1], 8, &raw);
        assert_eq!(page.next_progress.last_seen_uid, NonZeroU32::new(8));
    }

    #[tokio::test(start_paused = true)]
    async fn imap_logout_deadline_preserves_completed_page_branches() {
        let live = wire_live(4096, 8192);
        let raw = minimal_rfc822("sender@example.com", "logout");
        for branch in ["maximum", "empty", "populated"] {
            for protocol_refusal in [false, true] {
                let progress = if branch == "maximum" {
                    ImapProgress {
                        uid_validity: NonZeroU32::new(41),
                        last_seen_uid: NonZeroU32::new(u32::MAX),
                    }
                } else {
                    ImapProgress::default()
                };
                let mut steps = wire_auth();
                wire_examine(&mut steps);
                if branch != "maximum" {
                    wire_search(
                        &mut steps,
                        "SINCE 01-Jan-2024",
                        if branch == "empty" { "" } else { "7" },
                    );
                }
                if branch == "populated" {
                    wire_sizes(&mut steps, "7", &[(7, raw.len())]);
                    wire_body_start(&mut steps, 7, 4096);
                    wire_body_reply(&mut steps, 7, &raw);
                }
                steps.push(WireStep::Read("LOGOUT".into()));
                steps.push(WireStep::Mark("logout"));
                steps.push(if protocol_refusal {
                    WireStep::Reply("$TAG NO logout unavailable\r\n".into())
                } else {
                    WireStep::Stall
                });
                let mut run = wire_page(&live, steps, progress, 10, 8192, Arc::default());
                run.reach("logout").await;
                if !protocol_refusal {
                    run.advance(14).await;
                    assert!(run.result.is_none());
                    run.advance(2).await;
                }
                let (result, peer, _) = run.finish();
                let page = match result {
                    Some(Ok(page)) => page,
                    Some(Err(error)) => panic!("logout must not discard completed page: {error}"),
                    None => panic!("logout must stop waiting after 15 seconds"),
                };
                assert_eq!(peer, protocol_refusal.then_some(Ok(())));
                if branch == "populated" {
                    assert_eq!(page.emails.len(), 1);
                    assert_wire_email(&page.emails[0], 7, &raw);
                    assert_eq!(page.next_progress.last_seen_uid, NonZeroU32::new(7));
                } else {
                    assert!(page.emails.is_empty());
                    assert_eq!(page.next_progress.last_seen_uid, progress.last_seen_uid);
                }
                assert_eq!(page.next_progress.uid_validity, NonZeroU32::new(41));
            }
        }
    }

    struct WireConnector {
        live: LiveImap,
        connections: std::sync::Mutex<std::collections::VecDeque<tokio::io::DuplexStream>>,
        polls: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait]
    impl ImapConnector for WireConnector {
        async fn fetch_page(
            &self,
            since: DateTime<Utc>,
            limit: usize,
            progress: ImapProgress,
        ) -> Result<ImapFetchPage, ChannelError> {
            let io = self
                .connections
                .lock()
                .unwrap()
                .pop_front()
                .expect("prepared connection");
            self.live
                .fetch_page_with_connection(
                    since,
                    limit,
                    progress,
                    protocol_connect(io, self.polls.clone()),
                )
                .await
        }
    }

    #[tokio::test(start_paused = true)]
    async fn imap_timeout_releases_single_flight_and_preserves_retry_progress() {
        use std::sync::atomic::Ordering;
        let live = wire_live(4096, 8192);
        let first_polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let second_polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut first_steps = wire_auth();
        first_steps.extend([
            WireStep::Read("EXAMINE \"INBOX\"".into()),
            WireStep::Mark("first-held"),
            WireStep::Eof,
        ]);
        let mut healthy = wire_auth();
        wire_examine(&mut healthy);
        wire_search(&mut healthy, "SINCE 01-Jan-2024", "");
        wire_logout(&mut healthy);
        let mut first = wire_page(
            &live,
            first_steps,
            ImapProgress::default(),
            10,
            8192,
            first_polls.clone(),
        );
        let mut second = wire_page(
            &live,
            healthy,
            ImapProgress::default(),
            10,
            8192,
            second_polls.clone(),
        );
        first.reach("first-held").await;
        second.pump().await;
        assert_eq!(first_polls.load(Ordering::SeqCst), 1);
        assert_eq!(
            second_polls.load(Ordering::SeqCst),
            0,
            "waiting credential must not poll its connection future"
        );
        assert!(second.result.is_none());
        first.advance(16).await;
        let (result, peer, trace) = first.finish();
        assert!(
            matches!(result, Some(Err(ChannelError::Transport(ref text))) if text == "IMAP EXAMINE INBOX timed out (15s)")
        );
        assert_eq!(peer, Some(Ok(())));
        assert!(trace.iter().any(|line| line == "peer-eof"));
        second.pump().await;
        assert!(wire_ok(second).emails.is_empty());
        assert_eq!(second_polls.load(Ordering::SeqCst), 1);

        // Dropping a pending caller also releases the same permit.
        let mut stalled = wire_auth();
        stalled.extend([
            WireStep::Read("EXAMINE \"INBOX\"".into()),
            WireStep::Mark("cancel-held"),
            WireStep::Stall,
        ]);
        let mut cancelled = wire_page(
            &live,
            stalled,
            ImapProgress::default(),
            10,
            8192,
            Arc::default(),
        );
        cancelled.reach("cancel-held").await;
        drop(cancelled);
        let mut healthy = wire_auth();
        wire_examine(&mut healthy);
        wire_search(&mut healthy, "SINCE 01-Jan-2024", "");
        wire_logout(&mut healthy);
        let mut after_cancel = wire_page(
            &live,
            healthy,
            ImapProgress::default(),
            10,
            8192,
            Arc::default(),
        );
        after_cancel.pump().await;
        assert!(wire_ok(after_cancel).emails.is_empty());

        // Exercise the real legacy cursor wrapper, not a copied progress model.
        let raw = minimal_rfc822("sender@example.com", "retry");
        let (client1, peer1) = tokio::io::duplex(8192);
        let (client2, peer2) = tokio::io::duplex(8192);
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let fetcher = ImapFetcher::with_connector(WireConnector {
            live: wire_live(4096, 8192),
            connections: std::sync::Mutex::new([client1, client2].into_iter().collect()),
            polls: polls.clone(),
        });
        let mut fail = wire_auth();
        wire_examine(&mut fail);
        wire_search(&mut fail, "SINCE 01-Jan-2024", "7");
        wire_sizes(&mut fail, "7", &[(7, raw.len())]);
        wire_body_start(&mut fail, 7, 4096);
        fail.extend([WireStep::Mark("retry-body"), WireStep::Stall]);
        let trace = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut run = WireRun::new(
            fetcher.fetch_since(wire_since(), 10),
            protocol_peer(peer1, fail, trace.clone()),
            trace,
        );
        run.reach("retry-body").await;
        run.advance(17).await;
        wire_timeout(
            run,
            "IMAP UID FETCH body timed out (16s) for UID 7 (UIDVALIDITY 41)",
        );
        assert_eq!(
            *fetcher.legacy_progress.lock().await,
            ImapProgress::default()
        );
        let mut retry = wire_auth();
        wire_examine(&mut retry);
        wire_search(&mut retry, "SINCE 01-Jan-2024", "7");
        wire_sizes(&mut retry, "7", &[(7, raw.len())]);
        wire_body_start(&mut retry, 7, 4096);
        wire_body_reply(&mut retry, 7, &raw);
        wire_logout(&mut retry);
        let trace = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut run = WireRun::new(
            fetcher.fetch_since(wire_since(), 10),
            protocol_peer(peer2, retry, trace.clone()),
            trace,
        );
        run.pump().await;
        let emails = wire_ok(run);
        assert_eq!(emails.len(), 1);
        assert_wire_email(&emails[0], 7, &raw);
        assert_eq!(
            *fetcher.legacy_progress.lock().await,
            ImapProgress {
                uid_validity: NonZeroU32::new(41),
                last_seen_uid: NonZeroU32::new(7)
            }
        );
        assert_eq!(polls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn imap_protocol_pages_preserve_limits_and_dispositions() {
        let raw = minimal_rfc822("sender@example.com", "bounded page");
        let live = wire_live(4096, raw.len());
        let mut steps = wire_auth();
        wire_examine(&mut steps);
        wire_search(&mut steps, "SINCE 01-Jan-2024", "9 7 8 8");
        wire_sizes(
            &mut steps,
            "7,8,9",
            &[(9, raw.len()), (7, 4097), (8, raw.len())],
        );
        wire_body_start(&mut steps, 8, raw.len());
        wire_body_reply(&mut steps, 8, &raw);
        wire_logout(&mut steps);
        let mut run = wire_page(
            &live,
            steps,
            ImapProgress::default(),
            3,
            8192,
            Arc::default(),
        );
        run.pump().await;
        let trace = run.trace.lock().unwrap().clone();
        let page = wire_ok(run);
        assert_eq!(page.emails.len(), 2);
        assert!(
            matches!(&page.emails[0], SelectedMessage::Malformed { uid: 7, imap_external_id, reason: MalformedReason::TooLarge, raw_bytes: None } if imap_external_id == "imap:mail.example:41:7")
        );
        assert_wire_email(&page.emails[1], 8, &raw);
        assert_eq!(page.next_progress.last_seen_uid, NonZeroU32::new(8));
        let bodies: Vec<_> = trace
            .iter()
            .filter(|line| line.contains("BODY.PEEK"))
            .cloned()
            .collect();
        assert_eq!(
            bodies,
            vec![format!(
                "command:UID FETCH 8 BODY.PEEK[]<0.{}>",
                raw.len() + 1
            )]
        );

        let mut next = wire_auth();
        wire_examine(&mut next);
        wire_search(&mut next, "UID 9:*", "8 9 10");
        wire_sizes(&mut next, "9", &[(9, raw.len())]);
        wire_body_start(&mut next, 9, raw.len());
        wire_body_reply(&mut next, 9, &raw);
        wire_logout(&mut next);
        let mut run = wire_page(&live, next, page.next_progress, 1, 8192, Arc::default());
        run.pump().await;
        let page = wire_ok(run);
        assert_eq!(page.emails.len(), 1);
        assert_wire_email(&page.emails[0], 9, &raw);
        assert_eq!(page.next_progress.last_seen_uid, NonZeroU32::new(9));
    }
}
