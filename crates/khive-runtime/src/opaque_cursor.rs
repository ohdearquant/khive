//! Process-local authenticated envelopes shared by screened runtime readers.

use std::{ops::RangeInclusive, sync::OnceLock};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chacha20poly1305::{AeadInOut, KeyInit, Tag, XChaCha20Poly1305, XNonce};
use rand::{rngs::SysRng, TryRng};
use zeroize::Zeroizing;

const NONCE_BYTES: usize = 24;
const TAG_BYTES: usize = 16;
const OVERHEAD: usize = 1 + NONCE_BYTES + TAG_BYTES;

pub(crate) struct CursorCodec(pub(crate) Zeroizing<[u8; 32]>);

#[derive(Debug)]
pub(crate) enum CodecError {
    Invalid,
    Unavailable,
}

pub(crate) fn process_codec() -> Result<&'static CursorCodec, CodecError> {
    static CODEC: OnceLock<Result<CursorCodec, ()>> = OnceLock::new();
    CODEC
        .get_or_init(|| {
            let mut key = Zeroizing::new([0; 32]);
            SysRng.try_fill_bytes(key.as_mut()).map_err(|_| ())?;
            Ok(CursorCodec(key))
        })
        .as_ref()
        .map_err(|_| CodecError::Unavailable)
}

impl CursorCodec {
    pub(crate) fn seal_bytes(
        &self,
        version: u8,
        purpose: &[u8],
        fingerprint: &[u8; 32],
        mut body: Zeroizing<Vec<u8>>,
    ) -> Result<String, CodecError> {
        let cipher = XChaCha20Poly1305::new_from_slice(self.0.as_ref())
            .map_err(|_| CodecError::Unavailable)?;
        let mut nonce = [0; NONCE_BYTES];
        SysRng
            .try_fill_bytes(&mut nonce)
            .map_err(|_| CodecError::Unavailable)?;
        let aad = [purpose, &[version], fingerprint.as_slice()].concat();
        let tag = cipher
            .encrypt_inout_detached(&XNonce::from(nonce), &aad, body.as_mut_slice().into())
            .map_err(|_| CodecError::Unavailable)?;
        let capacity = OVERHEAD
            .checked_add(body.len())
            .ok_or(CodecError::Unavailable)?;
        let mut envelope = Vec::with_capacity(capacity);
        envelope.push(version);
        envelope.extend_from_slice(&nonce);
        envelope.extend_from_slice(&body);
        envelope.extend_from_slice(&tag);
        Ok(URL_SAFE_NO_PAD.encode(envelope))
    }

    pub(crate) fn open_bytes(
        &self,
        version: u8,
        purpose: &[u8],
        fingerprint: &[u8; 32],
        encoded: &str,
        length: RangeInclusive<usize>,
    ) -> Result<Zeroizing<Vec<u8>>, CodecError> {
        // Bound allocation before decoding by each purpose's admitted payload maximum.
        let max_encoded = OVERHEAD
            .checked_add(*length.end())
            .and_then(|bytes| bytes.div_ceil(3).checked_mul(4))
            .ok_or(CodecError::Invalid)?;
        if encoded.len() > max_encoded {
            return Err(CodecError::Invalid);
        }
        let envelope = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| CodecError::Invalid)?;
        let Some(body_len) = envelope.len().checked_sub(OVERHEAD) else {
            return Err(CodecError::Invalid);
        };
        if !length.contains(&body_len)
            || envelope[0] != version
            || URL_SAFE_NO_PAD.encode(&envelope) != encoded
        {
            return Err(CodecError::Invalid);
        }
        let nonce_end = 1 + NONCE_BYTES;
        let tag_start = nonce_end + body_len;
        let nonce: &XNonce = (&envelope[1..nonce_end])
            .try_into()
            .map_err(|_| CodecError::Invalid)?;
        let tag: &Tag = (&envelope[tag_start..])
            .try_into()
            .map_err(|_| CodecError::Invalid)?;
        let cipher = XChaCha20Poly1305::new_from_slice(self.0.as_ref())
            .map_err(|_| CodecError::Unavailable)?;
        let aad = [purpose, &[version], fingerprint.as_slice()].concat();
        let mut body = Zeroizing::new(envelope[nonce_end..tag_start].to_vec());
        cipher
            .decrypt_inout_detached(nonce, &aad, body.as_mut_slice().into(), tag)
            .map_err(|_| CodecError::Invalid)?;
        Ok(body)
    }
}
