//! The client offers only X448; it does not continue after a HelloRetryRequest.

use rustls::crypto::{ActiveKeyExchange, SharedSecret, SupportedKxGroup};
use rustls::{Error, NamedGroup, PeerMisbehaved};

#[derive(Debug)]
struct X448Group;

pub static X448: &dyn SupportedKxGroup = &X448Group;

impl SupportedKxGroup for X448Group {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let mut scalar = [0u8; 56];
        rustls::crypto::ring::default_provider().secure_random.fill(&mut scalar)?;
        let secret = x448::Secret::from(scalar); // clamps
        let public = *x448::PublicKey::from(&secret).as_bytes();
        Ok(Box::new(X448KeyExchange { secret, public }))
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X448
    }
}

struct X448KeyExchange {
    secret: x448::Secret,
    public: [u8; 56],
}

impl ActiveKeyExchange for X448KeyExchange {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, Error> {
        // from_bytes rejects wrong lengths and low-order points (all-zero output).
        let peer = x448::PublicKey::from_bytes(peer_pub_key).ok_or(PeerMisbehaved::InvalidKeyShare)?;
        let shared = self.secret.as_diffie_hellman(&peer).ok_or(PeerMisbehaved::InvalidKeyShare)?;
        Ok(SharedSecret::from(&shared.as_bytes()[..]))
    }

    fn pub_key(&self) -> &[u8] {
        &self.public
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X448
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(hex: &str) -> [u8; 56] {
        let mut out = [0u8; 56];
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
        }
        out
    }

    // RFC 7748 section 6.2 test vectors.
    const ALICE_PRIVATE: &str = "9a8f4925d1519f5775cf46b04b5800d4ee9ee8bae8bc5565d498c28dd9c9baf574a9419744897391006382a6f127ab1d9ac2d8c0a598726b";
    const ALICE_PUBLIC: &str = "9b08f7cc31b7e3e67d22d5aea121074a273bd2b83de09c63faa73d2c22c5d9bbc836647241d953d40c5b12da88120d53177f80e532c41fa0";
    const BOB_PUBLIC: &str = "3eb7a829b0cd20f5bcfc0b599b6feccf6da4627107bdb0d4f345b43027d8b972fc3e34fb4232a13ca706dcb57aec3dae07bdc1c67bf33609";
    const SHARED: &str = "07fff4181ac6cc95ec1c16a94a0f74d12da232ce40a77552281d282bb60c0b56fd2464c335543936521c24403085d59a449a5037514a879d";

    #[test]
    fn rfc7748_vectors() {
        let secret = x448::Secret::from(bytes(ALICE_PRIVATE));
        let public = *x448::PublicKey::from(&secret).as_bytes();
        assert_eq!(public, bytes(ALICE_PUBLIC));
        let exchange = Box::new(X448KeyExchange { secret, public });
        let shared = exchange.complete(&bytes(BOB_PUBLIC)).unwrap();
        assert_eq!(shared.secret_bytes(), &bytes(SHARED)[..]);
    }

    #[test]
    fn rejects_bad_peer_keys() {
        assert!(X448.start().unwrap().complete(&[0u8; 56]).is_err(), "low-order point");
        assert!(X448.start().unwrap().complete(&[9u8; 32]).is_err(), "wrong length");
        assert_eq!(X448.start().unwrap().pub_key().len(), 56);
    }
}
