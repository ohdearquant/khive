//! The DATA/body boundary for the pinned Lettre connection API (ADR-122 A5).

use khive_channel::ChannelError;
use lettre::{
    address::Envelope,
    transport::smtp::{
        client::AsyncSmtpConnection,
        commands::{Data, Mail, Rcpt},
        extension::{Extension, MailBodyParameter, MailParameter},
        response::{Response, Severity},
        Error,
    },
};

#[derive(Default)]
pub(super) struct Progress {
    body_started: bool,
    // Preserve a definite pre-body refusal if the old abort/QUIT cleanup stalls.
    // Final body replies return without cleanup awaits below.
    refused_before_body: Option<ChannelError>,
}

impl Progress {
    pub(super) fn deadline(&mut self, message: String) -> ChannelError {
        if let Some(refusal) = self.refused_before_body.take() {
            refusal
        } else if self.body_started {
            ChannelError::DeliveryUnknown(message)
        } else {
            ChannelError::Transport(message)
        }
    }
}

async fn pre_body_reply(
    connection: &mut AsyncSmtpConnection,
    progress: &mut Progress,
    reply: Result<Response, Error>,
) -> Result<Response, ChannelError> {
    match reply {
        Ok(reply) => Ok(reply),
        Err(error) => {
            progress.refused_before_body = Some(super::classify_smtp_send_error(
                error.is_permanent(),
                format!("SMTP send failed: {error}"),
            ));
            // Retain the established pre-body QUIT cleanup. The outcome is
            // already fixed above if the whole-exchange deadline interrupts it.
            connection.abort().await;
            Err(progress
                .refused_before_body
                .take()
                .expect("pre-body refusal retained through cleanup"))
        }
    }
}

pub(super) async fn send(
    connection: &mut AsyncSmtpConnection,
    envelope: &Envelope,
    email: &[u8],
    progress: &mut Progress,
) -> Result<(), ChannelError> {
    // Match Lettre 0.11.24's send checks and options. The connector never enables
    // partial recipients: any refused RCPT aborts before DATA.
    let mut options = Vec::new();
    if envelope
        .from()
        .into_iter()
        .chain(envelope.to())
        .any(|address| {
            let serialized: &str = address.as_ref();
            !serialized.is_ascii()
        })
    {
        if !connection
            .server_info()
            .supports_feature(Extension::SmtpUtfEight)
        {
            return Err(ChannelError::Transport(
                "SMTP send failed: Envelope contains non-ascii chars but server does not support SMTPUTF8".into(),
            ));
        }
        options.push(MailParameter::SmtpUtfEight);
    }
    if !email.is_ascii() {
        if !connection
            .server_info()
            .supports_feature(Extension::EightBitMime)
        {
            return Err(ChannelError::Transport(
                "SMTP send failed: Message contains non-ascii chars but server does not support 8BITMIME".into(),
            ));
        }
        options.push(MailParameter::Body(MailBodyParameter::EightBitMime));
    }
    let reply = connection
        .command(Mail::new(envelope.from().cloned(), options))
        .await;
    pre_body_reply(connection, progress, reply).await?;
    for address in envelope.to() {
        let reply = connection.command(Rcpt::new(address.clone(), vec![])).await;
        pre_body_reply(connection, progress, reply).await?;
    }
    let reply = connection.command(Data).await;
    let reply = pre_body_reply(connection, progress, reply).await?;
    if !reply.has_code(354) {
        // Do not send body bytes or QUIT into an unknown protocol phase. The
        // caller owns and drops this session, without putting it in the cache.
        return Err(ChannelError::Transport(format!(
            "SMTP DATA returned unexpected positive reply {}; expected 354",
            reply.code()
        )));
    }

    // No await separates this mark from polling Lettre's body operation. Its
    // encoder still owns dot-stuffing, line endings and the terminating dot.
    progress.body_started = true;
    match connection.message(email).await {
        Ok(reply) if reply.code().severity == Severity::PositiveCompletion => Ok(()),
        Ok(reply) => Err(ChannelError::DeliveryUnknown(format!(
            "SMTP body received non-final reply {}",
            reply.code()
        ))),
        Err(error) => match error.status().map(|code| code.severity) {
            Some(Severity::TransientNegativeCompletion) => Err(ChannelError::Transport(format!(
                "SMTP send failed: {error}"
            ))),
            Some(Severity::PermanentNegativeCompletion) => Err(ChannelError::PermanentTransport(
                format!("SMTP send failed: {error}"),
            )),
            _ => Err(ChannelError::DeliveryUnknown(format!(
                "SMTP body did not establish a final delivery outcome: {error}"
            ))),
        },
    }
    // No cleanup wait can replace a parsed final reply with a deadline error.
    // Failure drops the owned connection; only success returns it to the cache.
}
