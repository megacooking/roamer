//! Pairing with a one-time code, using OPAQUE (RFC 9807) from `opaque-ke`.
//!
//! OPAQUE lets both sides prove that they know the code without sending it or
//! anything that a listener could test guesses against. Both certificate
//! fingerprints go into its context, which both proofs cover. Someone in the
//! middle has to show each side a different certificate, so the proofs do not
//! match and pairing fails, even though both sides used the right code.
//!
//! Each run gives an attacker one guess. [`Offer`] limits the runs.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use opaque_ke::{
    CipherSuite, ClientLogin, ClientLoginFinishParameters, ClientRegistration,
    ClientRegistrationFinishParameters, CredentialFinalization, CredentialRequest,
    CredentialResponse, Identifiers, Ristretto255, ServerLogin, ServerLoginParameters,
    ServerRegistration, ServerSetup, TripleDh, ksf::Identity as NoStretching,
};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use sha2::Sha512;

use crate::identity::Fingerprint;

pub const VALID_FOR: Duration = Duration::from_secs(5 * 60);
pub const MAX_ATTEMPTS: u8 = 3;

const CONTEXT: &[u8] = b"remote-app-suite pairing v1";
const CREDENTIAL_ID: &[u8] = b"pairing-code";
// Crockford's base 32. It has no I, L, O or U, so a code is easy to read out.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const CODE_LENGTH: usize = 8;

struct Suite;

impl CipherSuite for Suite {
    type OprfCs = Ristretto255;
    type KeyExchange = TripleDh<Ristretto255, Sha512>;
    // Stretching slows down guessing by someone who stole the stored offer.
    // An offer lives for minutes, and whoever can read it already is the user.
    type Ksf = NoStretching;
}

/// Pairing did not work. It does not say why, so it cannot help a guesser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the pairing code is wrong, or someone is interfering with the connection")]
pub struct Rejected;

/// The certificates that each side sees on its connection.
#[derive(Debug, Clone, Copy)]
pub struct Parties {
    pub client: Fingerprint,
    pub host: Fingerprint,
}

impl Parties {
    // Not OPAQUE's identifiers: those are fixed when the code is made, and the
    // host does not know the client's certificate yet.
    fn context(&self) -> Vec<u8> {
        [CONTEXT, self.client.as_bytes(), self.host.as_bytes()].concat()
    }
}

/// A code to show to the user, with 40 random bits.
///
/// It has no `Debug`, so that it does not end up in a log.
pub struct Code(String);

impl Code {
    pub fn generate() -> Self {
        let mut random = [0; CODE_LENGTH];
        OsRng.fill_bytes(&mut random);
        // 32 divides 256, so every character is equally likely.
        let pick = |byte: &u8| char::from(ALPHABET[usize::from(byte % 32)]);
        Self(random.iter().map(pick).collect())
    }

    /// Reads what a user typed. Case, spaces, dashes and lookalikes do not matter.
    pub fn parse(typed: &str) -> Result<Self, InvalidCode> {
        let mut code = String::new();
        for c in typed.chars().filter(|c| !matches!(c, ' ' | '-')) {
            code.push(match c.to_ascii_uppercase() {
                'O' => '0',
                'I' | 'L' => '1',
                c if c.is_ascii() && ALPHABET.contains(&(c as u8)) => c,
                _ => return Err(InvalidCode),
            });
        }
        if code.len() != CODE_LENGTH {
            return Err(InvalidCode);
        }
        Ok(Self(code))
    }

    /// The code as `XXXX-XXXX`.
    pub fn show(&self) -> String {
        let (left, right) = self.0.split_at(CODE_LENGTH / 2);
        format!("{left}-{right}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a pairing code has 8 letters and digits, like 7KQ2-M9XD")]
pub struct InvalidCode;

/// What the host keeps while a code is valid. It does not contain the code.
#[derive(Clone, Serialize, Deserialize)]
pub struct Offer {
    #[serde(with = "hex")]
    setup: Vec<u8>,
    #[serde(with = "hex")]
    registration: Vec<u8>,
    expires_at: u64,
    attempts_left: u8,
}

/// The host's side between its two messages.
pub struct HostPairing(ServerLogin<Suite>);

impl Offer {
    pub fn new(code: &Code, now: SystemTime) -> Result<Self, Rejected> {
        let setup = ServerSetup::<Suite>::new(&mut OsRng);
        let password = code.0.as_bytes();
        let start = ClientRegistration::<Suite>::start(&mut OsRng, password).map_err(reject)?;
        let answer = ServerRegistration::start(&setup, start.message, CREDENTIAL_ID);
        let parameters = ClientRegistrationFinishParameters::default();
        let finish = start
            .state
            .finish(
                &mut OsRng,
                password,
                answer.map_err(reject)?.message,
                parameters,
            )
            .map_err(reject)?;
        Ok(Self {
            setup: setup.serialize().to_vec(),
            registration: ServerRegistration::finish(finish.message)
                .serialize()
                .to_vec(),
            expires_at: seconds(now + VALID_FOR),
            attempts_left: MAX_ATTEMPTS,
        })
    }

    pub fn is_usable(&self, now: SystemTime) -> bool {
        self.attempts_left > 0 && !self.is_expired(now)
    }

    pub fn is_expired(&self, now: SystemTime) -> bool {
        seconds(now) >= self.expires_at
    }

    /// Uses up one attempt. Store the result before answering the client, so
    /// that a client cannot get more guesses by hanging up early.
    pub fn use_attempt(&mut self, now: SystemTime) -> Result<(), Rejected> {
        if !self.is_usable(now) {
            return Err(Rejected);
        }
        self.attempts_left -= 1;
        Ok(())
    }

    /// Whether both came from the same code.
    pub fn is_same(&self, other: &Self) -> bool {
        self.setup == other.setup
    }

    /// Answers the client's first message.
    pub fn respond(
        &self,
        credential_request: &[u8],
        parties: Parties,
    ) -> Result<(HostPairing, Vec<u8>), Rejected> {
        let setup = ServerSetup::<Suite>::deserialize(&self.setup).map_err(reject)?;
        let registration = ServerRegistration::deserialize(&self.registration).map_err(reject)?;
        let request = CredentialRequest::deserialize(credential_request).map_err(reject)?;
        let context = parties.context();
        let start = ServerLogin::start(
            &mut OsRng,
            &setup,
            Some(registration),
            request,
            CREDENTIAL_ID,
            host_parameters(&context),
        )
        .map_err(reject)?;
        Ok((HostPairing(start.state), start.message.serialize().to_vec()))
    }
}

impl HostPairing {
    /// Checks that the client knows the code and sees the same certificates.
    pub fn finish(self, credential_finalization: &[u8], parties: Parties) -> Result<(), Rejected> {
        let message =
            CredentialFinalization::deserialize(credential_finalization).map_err(reject)?;
        self.0
            .finish(message, host_parameters(&parties.context()))
            .map_err(reject)?;
        Ok(())
    }
}

fn host_parameters(context: &[u8]) -> ServerLoginParameters<'_, 'static> {
    ServerLoginParameters {
        context: Some(context),
        identifiers: Identifiers::default(),
    }
}

/// The client's side between its two messages.
pub struct ClientPairing {
    state: ClientLogin<Suite>,
    code: Code,
}

impl ClientPairing {
    pub fn start(code: Code) -> Result<(Self, Vec<u8>), Rejected> {
        let start = ClientLogin::<Suite>::start(&mut OsRng, code.0.as_bytes()).map_err(reject)?;
        let message = start.message.serialize().to_vec();
        let state = start.state;
        Ok((Self { state, code }, message))
    }

    /// Checks that the host knows the code and sees the same certificates.
    /// After this the client can trust the host's certificate.
    pub fn finish(self, credential_response: &[u8], parties: Parties) -> Result<Vec<u8>, Rejected> {
        let response = CredentialResponse::deserialize(credential_response).map_err(reject)?;
        let context = parties.context();
        let parameters =
            ClientLoginFinishParameters::new(Some(&context), Identifiers::default(), None);
        let finish = self
            .state
            .finish(&mut OsRng, self.code.0.as_bytes(), response, parameters)
            .map_err(reject)?;
        Ok(finish.message.serialize().to_vec())
    }
}

fn reject<E>(_: E) -> Rejected {
    Rejected
}

fn seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Identity;

    fn someone() -> Fingerprint {
        Identity::generate().unwrap().fingerprint()
    }

    /// Runs a pairing in which each side sees its own idea of the parties.
    fn pair(
        offered: &str,
        typed: &str,
        host_sees: Parties,
        client_sees: Parties,
    ) -> Result<(), Rejected> {
        let code = Code::parse(offered).unwrap();
        let offer = Offer::new(&code, SystemTime::now())?;
        let (client, request) = ClientPairing::start(Code::parse(typed).unwrap())?;
        let (host, response) = offer.respond(&request, host_sees)?;
        host.finish(&client.finish(&response, client_sees)?, host_sees)
    }

    #[test]
    fn the_right_code_pairs() {
        let parties = Parties {
            client: someone(),
            host: someone(),
        };
        assert_eq!(pair("7KQ2-M9XD", "7kq2 m9xd", parties, parties), Ok(()));
    }

    #[test]
    fn a_wrong_code_does_not_pair() {
        let parties = Parties {
            client: someone(),
            host: someone(),
        };
        let result = pair("7KQ2-M9XD", "7KQ2-M9XE", parties, parties);
        assert_eq!(result, Err(Rejected));
    }

    #[test]
    fn someone_in_the_middle_cannot_relay_the_right_code() {
        let (client, host, middle) = (someone(), someone(), someone());
        let host_sees = Parties {
            client: middle,
            host,
        };
        let client_sees = Parties {
            client,
            host: middle,
        };
        let code = "7KQ2-M9XD";
        assert_eq!(pair(code, code, host_sees, client_sees), Err(Rejected));
        // One differing certificate is enough.
        let honest = Parties { client, host };
        assert_eq!(pair(code, code, host_sees, honest), Err(Rejected));
        assert_eq!(pair(code, code, honest, client_sees), Err(Rejected));
    }

    #[test]
    fn an_offer_runs_out_of_attempts_and_time() {
        let now = SystemTime::now();
        let mut offer = Offer::new(&Code::generate(), now).unwrap();
        assert!(!offer.is_usable(now + VALID_FOR));
        assert_eq!(offer.use_attempt(now + VALID_FOR), Err(Rejected));
        for _ in 0..MAX_ATTEMPTS {
            offer.use_attempt(now).unwrap();
        }
        assert_eq!(offer.use_attempt(now), Err(Rejected));
    }

    #[test]
    fn codes_survive_being_read_out_and_are_checked() {
        let code = Code::generate();
        assert_eq!(Code::parse(&code.show()).unwrap().0, code.0);
        assert_eq!(Code::parse("oil0-0000").unwrap().0, "01100000");
        for bad in ["", "7KQ2", "7KQ2-M9XDD", "7KQ2-M9X!", "7KQ2-M9XÄ"] {
            assert!(Code::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn garbage_is_rejected_without_a_panic() {
        let parties = Parties {
            client: someone(),
            host: someone(),
        };
        let offer = Offer::new(&Code::generate(), SystemTime::now()).unwrap();
        assert!(offer.respond(b"", parties).is_err());
        assert!(offer.respond(&[0; 96], parties).is_err());
        let (client, _) = ClientPairing::start(Code::generate()).unwrap();
        assert!(client.finish(&[255; 320], parties).is_err());
    }
}
