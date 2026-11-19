//! One-time-code pairing.
//!
//! A six digit code has only about 20 bits of entropy, so it is never used as
//! a key directly. Both devices run SPAKE2 (a password-authenticated key
//! exchange) with the code as the password. An attacker who is not shown the
//! code gets exactly one online guess per attempt and learns nothing that
//! would allow testing further guesses offline.
//!
//! The exchange is bound to the TLS identities of both devices: the public
//! keys each side observed in the handshake are fed into SPAKE2 as party
//! identities and into the key-confirmation transcript. A man in the middle
//! necessarily presents different keys to the two sides, which makes the
//! confirmations fail.

use std::time::Duration;

use spake2::{Ed25519Group, Identity as SpakeIdentity, Password, Spake2};
use zeroize::Zeroizing;

use crate::id::PublicKey;
use crate::util::{ct_eq, hkdf32, sha256};
use crate::{Error, Result};

/// Number of decimal digits in a pairing code.
pub const CODE_DIGITS: usize = 6;
/// How long a displayed code stays valid.
pub const CODE_TTL: Duration = Duration::from_secs(5 * 60);
/// Failed attempts after which a displayed code is burned.
pub const MAX_ATTEMPTS: u32 = 3;

/// Generate a uniformly distributed six digit code.
pub fn generate_code() -> String {
    const RANGE: u32 = 1_000_000;
    // Rejection sampling removes the modulo bias.
    let limit = u32::MAX - (u32::MAX % RANGE);
    loop {
        let value = getrandom::u32().expect("operating system RNG is unavailable");
        if value < limit {
            return format!("{:0width$}", value % RANGE, width = CODE_DIGITS);
        }
    }
}

/// Accept user input such as `"123 456"` or `"123-456"`.
pub fn normalize_code(input: &str) -> Result<String> {
    let digits: String = input
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    if digits.len() != CODE_DIGITS || !digits.chars().all(|c| c.is_ascii_digit()) {
        return Err(Error::InvalidInput(format!(
            "a pairing code has exactly {CODE_DIGITS} digits"
        )));
    }
    Ok(digits)
}

/// Which side of the exchange we are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The device that typed the code (SPAKE2 side A).
    Joiner,
    /// The device that displayed the code (SPAKE2 side B).
    Host,
}

/// An in-flight SPAKE2 exchange.
pub struct Pake {
    state: Spake2<Ed25519Group>,
    role: Role,
    joiner: PublicKey,
    host: PublicKey,
    own_msg: Vec<u8>,
}

/// Result of a finished exchange.
///
/// If both sides used the same code and saw the same pair of public keys the
/// values are identical on both sides; otherwise they are unrelated.
pub struct PakeKeys {
    confirm_host: Zeroizing<[u8; 32]>,
    confirm_joiner: Zeroizing<[u8; 32]>,
}

impl Pake {
    /// Start the exchange. `joiner` and `host` are the long-term public keys
    /// as authenticated by the transport (own key and observed peer key).
    /// Returns the state and the message to send to the peer.
    pub fn start(role: Role, code: &str, joiner: &PublicKey, host: &PublicKey) -> (Pake, Vec<u8>) {
        let password = Password::new(code.as_bytes());
        let id_a = SpakeIdentity::new(joiner.as_bytes());
        let id_b = SpakeIdentity::new(host.as_bytes());
        let (state, msg) = match role {
            Role::Joiner => Spake2::<Ed25519Group>::start_a(&password, &id_a, &id_b),
            Role::Host => Spake2::<Ed25519Group>::start_b(&password, &id_a, &id_b),
        };
        (
            Pake {
                state,
                role,
                joiner: *joiner,
                host: *host,
                own_msg: msg.clone(),
            },
            msg,
        )
    }

    /// Process the peer's message and derive the confirmation keys.
    pub fn finish(self, peer_msg: &[u8]) -> Result<PakeKeys> {
        let (msg_a, msg_b) = match self.role {
            Role::Joiner => (self.own_msg.as_slice(), peer_msg),
            Role::Host => (peer_msg, self.own_msg.as_slice()),
        };
        let transcript = sha256(&[
            b"freedrop/pair/v1/transcript",
            &(msg_a.len() as u32).to_be_bytes(),
            msg_a,
            &(msg_b.len() as u32).to_be_bytes(),
            msg_b,
            self.joiner.as_bytes(),
            self.host.as_bytes(),
        ]);
        let shared = Zeroizing::new(
            self.state
                .finish(peer_msg)
                .map_err(|e| Error::Pairing(format!("invalid key exchange message: {e:?}")))?,
        );
        Ok(PakeKeys {
            confirm_host: Zeroizing::new(hkdf32(
                &shared,
                &transcript,
                b"freedrop/pair/v1/confirm-host",
            )),
            confirm_joiner: Zeroizing::new(hkdf32(
                &shared,
                &transcript,
                b"freedrop/pair/v1/confirm-joiner",
            )),
        })
    }
}

impl PakeKeys {
    /// The confirmation value `role` sends to prove it derived the same key.
    pub fn confirmation(&self, role: Role) -> [u8; 32] {
        match role {
            Role::Host => *self.confirm_host,
            Role::Joiner => *self.confirm_joiner,
        }
    }

    /// Check the confirmation value received from the side playing `role`.
    pub fn verify(&self, role: Role, received: &[u8]) -> bool {
        ct_eq(&self.confirmation(role), received)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Identity;

    fn run(code_joiner: &str, code_host: &str) -> (PakeKeys, PakeKeys) {
        let joiner = Identity::generate().public_key();
        let host = Identity::generate().public_key();
        let (j, msg_j) = Pake::start(Role::Joiner, code_joiner, &joiner, &host);
        let (h, msg_h) = Pake::start(Role::Host, code_host, &joiner, &host);
        (j.finish(&msg_h).unwrap(), h.finish(&msg_j).unwrap())
    }

    #[test]
    fn codes_are_six_digits() {
        for _ in 0..200 {
            let code = generate_code();
            assert_eq!(code.len(), 6);
            assert!(code.chars().all(|c| c.is_ascii_digit()));
        }
    }

    #[test]
    fn code_input_is_normalised() {
        assert_eq!(normalize_code(" 123 456 ").unwrap(), "123456");
        assert_eq!(normalize_code("123-456").unwrap(), "123456");
        assert!(normalize_code("12345").is_err());
        assert!(normalize_code("1234567").is_err());
        assert!(normalize_code("12a456").is_err());
        assert!(normalize_code("１２３４５６").is_err());
    }

    #[test]
    fn correct_code_confirms_in_both_directions() {
        let (joiner, host) = run("483920", "483920");
        assert!(joiner.verify(Role::Host, &host.confirmation(Role::Host)));
        assert!(host.verify(Role::Joiner, &joiner.confirmation(Role::Joiner)));
        // The two directions use different keys, so a reflected value fails.
        assert!(!joiner.verify(Role::Host, &joiner.confirmation(Role::Joiner)));
    }

    #[test]
    fn wrong_code_fails_confirmation() {
        let (joiner, host) = run("483920", "483921");
        assert!(!joiner.verify(Role::Host, &host.confirmation(Role::Host)));
        assert!(!host.verify(Role::Joiner, &joiner.confirmation(Role::Joiner)));
    }

    #[test]
    fn man_in_the_middle_with_the_right_code_relay_fails() {
        // Joiner and host both use the right code, but each sees the
        // attacker's key instead of the other's (the attacker relays the
        // SPAKE2 messages unchanged).
        let joiner = Identity::generate().public_key();
        let host = Identity::generate().public_key();
        let mallory = Identity::generate().public_key();
        let (j, msg_j) = Pake::start(Role::Joiner, "111222", &joiner, &mallory);
        let (h, msg_h) = Pake::start(Role::Host, "111222", &mallory, &host);
        let joiner_keys = j.finish(&msg_h).unwrap();
        let host_keys = h.finish(&msg_j).unwrap();
        assert!(!joiner_keys.verify(Role::Host, &host_keys.confirmation(Role::Host)));
        assert!(!host_keys.verify(Role::Joiner, &joiner_keys.confirmation(Role::Joiner)));
    }

    #[test]
    fn garbage_messages_are_rejected() {
        let joiner = Identity::generate().public_key();
        let host = Identity::generate().public_key();
        let (h, _) = Pake::start(Role::Host, "000000", &joiner, &host);
        assert!(h.finish(b"short").is_err());
        // A host message replayed to a host has the wrong side marker.
        let (h1, msg_h1) = Pake::start(Role::Host, "000000", &joiner, &host);
        let (h2, _) = Pake::start(Role::Host, "000000", &joiner, &host);
        drop(h1);
        assert!(h2.finish(&msg_h1).is_err());
    }
}
