//! Serialize a TeamSpeak clientinit command for an already trusted setup.
//! Adapted from the MIT-licensed HoneyBBQ client initialization command.
//! See docs/client-init.md and third-party/HoneyBBQ/LICENSE.

use super::{
    init1::{ClientBuild, ClientPlatform},
    Authentication, PeerFingerprint, SetupToken, VerifiedPeer,
};
use crate::control::Context;
use std::net::SocketAddr;

#[cfg(test)]
mod tests;

// Local resource limits in UTF-8 bytes.
const MAX_FIELD: usize = 256;
const MAX_METADATA: usize = 1024;
const MAX_COMMAND: usize = 4096;
const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    StaleSetup,
    Unauthorized,
    InputUnavailable,
    InvalidInput,
    Limit,
}

/// Fresh sample of the active connection. Return no sample on cancellation,
/// loss of trust, or any uncertainty about the current setup.
#[derive(Clone, Copy)]
pub struct LiveSetup {
    pub context: Context,
    pub token: SetupToken,
    pub fingerprint: PeerFingerprint,
    pub endpoint: SocketAddr,
}

/// One serialization attempt for the setup that supplied this evidence.
/// The backend holds it only until encoding or cancellation.
pub struct SetupBinding {
    context: Context,
    token: SetupToken,
    fingerprint: PeerFingerprint,
    endpoint: SocketAddr,
}

impl SetupBinding {
    pub fn context(&self) -> Context {
        self.context
    }

    pub fn matches(&self, token: SetupToken) -> bool {
        self.token == token
    }

    /// Fingerprint for the connection's authorization policy.
    pub fn fingerprint(&self) -> PeerFingerprint {
        self.fingerprint
    }

    /// Compare the transport peer with the exact route verified by the driver.
    pub fn matches_endpoint(&self, endpoint: SocketAddr) -> bool {
        self.endpoint == endpoint
    }
}

impl VerifiedPeer {
    /// Capture the serializer binding before giving the peer evidence to the
    /// key port. Keep the binding on this exact pending connection.
    /// Only the first call on this verified handshake can issue a binding.
    pub fn take_client_init_binding(&mut self) -> Option<SetupBinding> {
        if self.client_init_taken {
            return None;
        }
        self.client_init_taken = true;
        Some(SetupBinding {
            context: self.context(),
            token: self.token,
            fingerprint: self.fingerprint(),
            endpoint: self.endpoint,
        })
    }
}

/// A borrowed, already transformed server password in its wire representation.
pub struct TransformedServerPassword<'a>(&'a str);

impl<'a> TransformedServerPassword<'a> {
    /// Accept the canonical padded base64 shape of a 20-byte digest.
    /// The caller is responsible for the provenance of this credential.
    pub fn from_wire(value: &'a str) -> Result<Self, Error> {
        let [prefix @ .., last, b'='] = value.as_bytes() else {
            return Err(Error::InvalidInput);
        };
        if prefix.len() != 26
            || !prefix.iter().all(|byte| BASE64.contains(byte))
            || !BASE64.iter().step_by(4).any(|byte| byte == last)
        {
            return Err(Error::InvalidInput);
        }
        Ok(Self(value))
    }
}

/// Explicit input borrowed for the current setup. Empty strings omit the
/// optional default channel, metadata and phonetic nickname.
pub struct ClientInput<'a> {
    pub nickname: &'a str,
    /// Availability of the actual playback route.
    pub output_hardware: bool,
    pub default_channel: &'a str,
    pub server_password: Option<TransformedServerPassword<'a>>,
    pub metadata: &'a str,
    /// Offset from the identity used in the completed setup.
    pub key_offset: u64,
    pub phonetic_nickname: &'a str,
}

/// Call on the same trusted connection after its identity exchange completes.
/// The policy must confirm that setup is still current and authorize the exact
/// build and app-specific hardware identifier treatment for this peer.
/// The backend keeps capture closed for the muted join.
///
/// Pair the binding with a fresh read of the authenticated transport's
/// live setup. Return None on cancellation or uncertainty. Never replay a
/// cached sample. Keep the same serialized owner through consumption.
///
/// Input is requested only after the setup, platform and policy checks pass.
/// Each call consumes the binding, including on error.
/// The consumer receives a private borrow for this call. Keep the command and
/// its input out of logs, diagnostics and persistent state.
pub fn encode<'a>(
    authentication: &Authentication,
    (binding, mut current): (SetupBinding, impl FnMut() -> Option<LiveSetup>),
    build: &ClientBuild<'_>,
    hardware_id: &str,
    authorize: impl FnOnce(&SetupBinding, &ClientBuild<'_>, &str) -> bool,
    provide: impl FnOnce(&Authentication) -> Result<ClientInput<'a>, Error>,
    consume: impl FnOnce(&str),
) -> Result<(), Error> {
    if authentication.context() != binding.context() || !binding.matches(authentication.token()) {
        return Err(Error::StaleSetup);
    }
    if !build.matches_platform(binding.endpoint) {
        return Err(Error::Unauthorized);
    }
    validate_text(hardware_id, MAX_FIELD)?;
    if hardware_id.is_empty() {
        return Err(Error::InvalidInput);
    }
    let mut check_setup = || {
        let live = current().ok_or(Error::StaleSetup)?;
        if live.context == binding.context
            && live.token == binding.token
            && live.fingerprint == binding.fingerprint
            && live.endpoint == binding.endpoint
        {
            Ok(())
        } else {
            Err(Error::StaleSetup)
        }
    };
    check_setup()?;
    if !authorize(&binding, build, hardware_id) {
        return Err(Error::Unauthorized);
    }
    check_setup()?;
    let input = provide(authentication);
    check_setup()?;
    let input = input?;
    validate_text(input.nickname, MAX_FIELD)?;
    validate_text(input.default_channel, MAX_FIELD)?;
    validate_text(input.metadata, MAX_METADATA)?;
    validate_text(input.phonetic_nickname, MAX_FIELD)?;
    if input.nickname.trim().is_empty() {
        return Err(Error::InvalidInput);
    }

    let platform = match build.platform() {
        ClientPlatform::Android => "Android",
        ClientPlatform::Ios => "iOS",
        ClientPlatform::Windows => "Windows",
    };
    let signature = encode_signature(build.signature());
    let offset = input.key_offset.to_string();
    let fields = [
        ("client_nickname", input.nickname),
        ("client_version", build.version()),
        ("client_platform", platform),
        ("client_input_hardware", "0"),
        (
            "client_output_hardware",
            if input.output_hardware { "1" } else { "0" },
        ),
        ("client_default_channel", input.default_channel),
        ("client_default_channel_password", ""),
        (
            "client_server_password",
            input.server_password.map_or("", |password| password.0),
        ),
        ("client_meta_data", input.metadata),
        ("client_version_sign", signature.as_str()),
        ("client_key_offset", offset.as_str()),
        ("client_nickname_phonetic", input.phonetic_nickname),
        ("client_default_token", ""),
        ("hwid", hardware_id),
    ];
    let verb = "clientinit";
    let length = verb.len()
        + fields
            .iter()
            .map(|(name, value)| {
                2 + name.len()
                    + value.len()
                    + value.chars().filter(|&ch| escape(ch).is_some()).count()
            })
            .sum::<usize>();
    if length > MAX_COMMAND {
        return Err(Error::Limit);
    }

    let mut command = String::with_capacity(length);
    command.push_str(verb);
    for (name, value) in fields {
        command.push(' ');
        command.push_str(name);
        command.push('=');
        for ch in value.chars() {
            if let Some(escaped) = escape(ch) {
                command.push('\\');
                command.push(escaped);
            } else {
                command.push(ch);
            }
        }
    }
    check_setup()?;
    consume(&command);
    Ok(())
}

fn validate_text(value: &str, max_bytes: usize) -> Result<(), Error> {
    if value.len() > max_bytes {
        return Err(Error::Limit);
    }
    if value.chars().any(char::is_control) {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

fn escape(ch: char) -> Option<char> {
    match ch {
        ' ' => Some('s'),
        '|' => Some('p'),
        '/' | '\\' => Some(ch),
        _ => None,
    }
}

fn encode_signature(signature: &[u8; 64]) -> String {
    let mut encoded = String::with_capacity(88);
    let [prefix @ .., last] = signature;
    for &[a, b, c] in prefix.as_chunks::<3>().0 {
        encoded.push(char::from(BASE64[usize::from(a >> 2)]));
        encoded.push(char::from(BASE64[usize::from((a & 3) << 4 | b >> 4)]));
        encoded.push(char::from(BASE64[usize::from((b & 15) << 2 | c >> 6)]));
        encoded.push(char::from(BASE64[usize::from(c & 63)]));
    }
    encoded.push(char::from(BASE64[usize::from(last >> 2)]));
    encoded.push(char::from(BASE64[usize::from((last & 3) << 4)]));
    encoded.push_str("==");
    encoded
}
