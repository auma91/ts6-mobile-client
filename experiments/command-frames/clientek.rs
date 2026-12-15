//! Outbound pre-key clientek framing. The public placeholders convey no trust.
//!
//! The fixed Command position and flag follow HoneyBBQ transport/handler.ts
//! at bbf22d8bc5323c33399cc71fb2e076588b757323. See the framing README for the
//! pinned transport references and MIT notice.

use super::{CommandCipher, Datagram, CLIENT_HEADER_LEN, MODERN_COMMAND, TAG_LEN};
use eax::aead::{AeadInPlace, KeyInit};
use zeroize::Zeroizing;

const HEADER: [u8; CLIENT_HEADER_LEN] = [0, 1, 0, 0, MODERN_COMMAND];
const PREFIX: &[u8] = b"clientek ek=";
const PROOF_FIELD: &[u8] = b"proof=";
const KEY_LEN: usize = 32;
const MAX_DER_LEN: usize = 72;
// Allow up to two wire bytes per Base64 character, including slash escapes.
const MAX_COMMAND_LEN: usize =
    PREFIX.len() + 1 + PROOF_FIELD.len() + 8 * (KEY_LEN.div_ceil(3) + MAX_DER_LEN.div_ceil(3));
const P256_ORDER: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xbc, 0xe6, 0xfa, 0xad, 0xa7, 0x17, 0x9e, 0x84, 0xf3, 0xb9, 0xca, 0xc2, 0xfc, 0x63, 0x25, 0x51,
];

#[derive(Debug, PartialEq, Eq)]
pub enum ClientEkError {
    InvalidCommand,
    EncryptionFailed,
}

/// Seal one canonical clientek for the original pre-key attempt.
///
/// The original disposable key owner must verify these exact command bytes
/// before calling this function. The checks here cover encoding only.
/// Supply the two public placeholders explicitly. Anyone can read or forge
/// the result.
///
/// This uses outbound Command ID 1 at generation 0, provisional client ID 0,
/// and NewProtocol without fragmentation or compression. Seal once per attempt
/// and retain the returned datagram for byte-identical retries. The next outbound
/// Command position is ID 2 at generation 0.
pub fn seal(
    command: &[u8],
    placeholder_key: [u8; 16],
    placeholder_nonce: [u8; 16],
) -> Result<Datagram, ClientEkError> {
    if command.len() > MAX_COMMAND_LEN || validate_command(command).is_none() {
        return Err(ClientEkError::InvalidCommand);
    }

    const OVERHEAD: usize = TAG_LEN + CLIENT_HEADER_LEN;
    let mut frame = Zeroizing::new(Vec::with_capacity(OVERHEAD + command.len()));
    frame.extend_from_slice(&[0; TAG_LEN]);
    frame.extend_from_slice(&HEADER);
    frame.extend_from_slice(command);
    let (prefix, body) = frame.split_at_mut(OVERHEAD);
    let (tag, header) = prefix.split_at_mut(TAG_LEN);
    let mac = CommandCipher::new((&placeholder_key).into())
        .encrypt_in_place_detached((&placeholder_nonce).into(), header, body)
        .map_err(|_| ClientEkError::EncryptionFailed)?;
    tag.copy_from_slice(&mac);
    Ok(Datagram(frame))
}

fn validate_command(command: &[u8]) -> Option<()> {
    let mut fields = command
        .strip_prefix(PREFIX)?
        .splitn(2, |&byte| byte == b' ');
    let ek = fields.next()?;
    let proof = fields.next()?.strip_prefix(PROOF_FIELD)?;
    if decode_base64(ek, &mut [0; KEY_LEN])? != KEY_LEN {
        return None;
    }
    let mut der = [0; MAX_DER_LEN];
    let len = decode_base64(proof, &mut der)?;
    let [0x30, sequence_len, sequence @ ..] = &der[..len] else {
        return None;
    };
    (usize::from(*sequence_len) == sequence.len()
        && take_scalar(sequence)
            .and_then(take_scalar)
            .is_some_and(<[u8]>::is_empty))
    .then_some(())
}

fn decode_base64(value: &[u8], output: &mut [u8]) -> Option<usize> {
    let (digits, padding) = if let Some(digits) = value.strip_suffix(b"==") {
        (digits, 2)
    } else if let Some(digits) = value.strip_suffix(b"=") {
        (digits, 1)
    } else {
        (value, 0)
    };
    let mut digits = digits.iter().copied();
    let mut word = 0u16;
    let mut bits = 0;
    let mut len = 0;
    while let Some(byte) = digits.next() {
        let digit = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'\\' if digits.next() == Some(b'/') => 63,
            _ => return None,
        };
        word = (word << 6) | u16::from(digit);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            *output.get_mut(len)? = (word >> bits) as u8;
            len += 1;
        }
    }
    // Canonical Base64 requires exact padding and zero unused low bits.
    (matches!((bits, padding), (0, 0) | (2, 1) | (4, 2)) && word & ((1 << bits) - 1) == 0)
        .then_some(len)
}

fn take_scalar(input: &[u8]) -> Option<&[u8]> {
    let [0x02, len, bytes @ ..] = input else {
        return None;
    };
    let (integer, remaining) = bytes.split_at_checked(usize::from(*len))?;
    // DER integers are minimal and signed. A leading zero is required only
    // to keep a magnitude with its top bit set positive.
    let magnitude = match integer {
        [0, 0x80..=0xff, ..] => &integer[1..],
        [1..=0x7f, ..] => integer,
        _ => return None,
    };
    (magnitude.len() <= P256_ORDER.len()
        && (magnitude.len() < P256_ORDER.len() || magnitude < P256_ORDER.as_slice()))
    .then_some(remaining)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::Aes128;
    use eax::{aead::consts::U8, Eax};

    const KEY: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    const NONCE: [u8; 16] = [
        16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31,
    ];
    const EK: &str = r"++\/\/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
    const PROOF: &str = "MAYCAQECAQI=";

    fn command(proof: &str) -> String {
        format!("clientek ek={EK} proof={proof}")
    }

    #[test]
    fn exact_pre_key_header_and_independent_decryption() {
        let command = command(PROOF);
        let datagram = seal(command.as_bytes(), KEY, NONCE).unwrap();
        let wire = datagram.as_bytes();
        assert_eq!(wire.len(), 13 + command.len());
        let (tag, packet) = wire.split_at(8);
        let (header, ciphertext) = packet.split_at(5);
        // Tag calculated offline with separate AES-CBC CMAC and AES-CTR.
        assert_eq!(tag, [0x8d, 0x48, 0xf2, 0xde, 0x04, 0xcd, 0x95, 0x76]);
        assert_eq!(header, [0, 1, 0, 0, 0x22]);
        let cipher = Eax::<Aes128, U8>::new((&KEY).into());
        let mut plaintext = ciphertext.to_vec();
        cipher
            .decrypt_in_place_detached((&NONCE).into(), header, &mut plaintext, tag.into())
            .unwrap();
        assert_eq!(plaintext, command.as_bytes());

        let first_send = wire.to_vec();
        assert_eq!(datagram.as_bytes(), first_send);
    }

    #[test]
    fn accepts_canonical_der_widths_and_padding() {
        for proof in [
            PROOF,
            "MEQCIAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAiACAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAg==",
            concat!(
                r"MEYCIQD+\/v7+\/v7+\/v7+\/v7+",
                r"\/v7+\/v7+\/v7+\/v7+\/v7+\/v7+",
                r"\/gIhAPv7+\/v7+\/v7+\/v7+\/v7",
                r"+\/v7+\/v7+\/v7+\/v7+\/v7+\/v7",
            ),
            concat!(
                r"MCYCIQD\/\/\/\/\/AAAAAP\/\/\/\/\/\/",
                r"\/\/\/\/vOb6racXnoTzucrC\/GMl",
                "UAIBAQ==",
            ),
        ] {
            let command = command(proof);
            let datagram = seal(command.as_bytes(), KEY, NONCE)
                .unwrap_or_else(|error| panic!("{proof}: {error:?}"));
            assert_eq!(datagram.as_bytes().len(), 13 + command.len());
        }
    }

    #[test]
    fn rejects_noncanonical_or_injected_commands() {
        let valid = command(PROOF);
        for invalid in [
            String::new(),
            "clientinit".into(),
            valid.replace("clientek ", "Clientek "),
            format!("clientek proof={PROOF} ek={EK}"),
            format!("clientek ek={EK}"),
            format!("clientek ek={EK} proof="),
            valid.replace(" proof=", "  proof="),
            valid.replace(" proof=", "\tproof="),
            valid.replace(" proof=", " ek=extra proof="),
            valid.replace(EK, "AA=="),
            valid.replace(r"\/", "/"),
            valid.replace(r"\/", r"\s"),
            valid.replace("++", "-_"),
            valid.replace("A= proof", "B= proof"),
            valid.replace("A= proof", "A proof"),
            command("MAYCAQECAQJ="),
            command("MAYCAQECAQI"),
            command("MAYCAQECAQI=="),
            format!("{valid} "),
            format!("{valid}\0"),
            format!("{valid}\r\nclientinit"),
            format!("{valid}|clientinit"),
            format!("{valid} proof={PROOF}"),
            command(&"AAAA".repeat(25)),
            command(&"A".repeat(500)),
        ] {
            assert_eq!(
                seal(invalid.as_bytes(), KEY, NONCE).err(),
                Some(ClientEkError::InvalidCommand),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn rejects_malformed_or_out_of_range_der() {
        for proof in [
            "MAYCAYACAQE=",                                             // Negative integer
            "MAcCAgABAgEB",                                             // Redundant sign padding
            "MAYCAQACAQE=",                                             // Zero
            "MAYCAQECAQIA",                                             // Trailing byte
            "MAYCAQECAQ==",                                             // Truncated integer
            "MIEGAgEBAgEC", // Nonminimal sequence length
            "MCYCIQEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAIBAQ==", // 33-byte magnitude
            concat!(
                r"MCYCIQD\/\/\/\/\/AAAAAP\/\/\/\/\/\/",
                r"\/\/\/\/vOb6racXnoTzucrC\/GMl",
                "UQIBAQ==", // Curve order
            ),
        ] {
            assert_eq!(
                seal(command(proof).as_bytes(), KEY, NONCE).err(),
                Some(ClientEkError::InvalidCommand),
                "{proof}"
            );
        }
    }
}
