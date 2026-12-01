//! Cryptographic utilities for `SteelMC`, focused on RSA signing and verification
//! for secure chat message validation.
//!
//! This module implements the cryptographic primitives needed for Minecraft's
//! signed chat system, including RSA key pair generation, `SHA256withRSA` signing,
//! and signature verification.
#![expect(
    missing_docs,
    reason = "crypto has a small public surface pending API documentation"
)]
#![expect(
    clippy::absolute_paths,
    clippy::manual_let_else,
    clippy::missing_panics_doc,
    reason = "crypto code keeps direct error-path tests and small explicit RSA type paths"
)]
pub mod key_store;
pub mod rsa_utils;
pub mod signature;

pub use rsa_utils::{CryptError, generate_key_pair, public_key_from_bytes, public_key_to_bytes};
pub use signature::{SignatureUpdater, SignatureValidator, Signer};

/// Signing algorithm used for chat messages (`SHA256withRSA`)
pub const SIGNING_ALGORITHM: &str = "SHA256withRSA";

/// Size of RSA signatures in bytes (for 1024-bit RSA keys, signatures are 128 bytes)
/// Note: Minecraft protocol specifies 256 bytes, but 1024-bit RSA produces 128-byte signatures
pub const SIGNATURE_BYTES: usize = 128;

/// Size of RSA keys in bits
pub const RSA_KEY_BITS: usize = 1024;

#[cfg(test)]
mod tests {
    use super::signature::{RsaPrivateKeySigner, RsaPublicKeyValidator};
    use super::{
        RSA_KEY_BITS, SIGNATURE_BYTES, SIGNING_ALGORITHM, SignatureValidator, Signer,
        generate_key_pair, public_key_from_bytes, public_key_to_bytes,
    };

    #[test]
    fn keypair_der_roundtrip_and_signature_pipeline() {
        assert_eq!(SIGNING_ALGORITHM, "SHA256withRSA");
        assert_eq!(RSA_KEY_BITS, 1024);
        assert_eq!(SIGNATURE_BYTES, 128);

        let (private_key, public_key) = generate_key_pair().expect("RSA keypair generates");
        let der = public_key_to_bytes(&public_key).expect("public key encodes to DER");
        let decoded_public = public_key_from_bytes(&der).expect("DER decodes back to public key");
        assert_eq!(public_key, decoded_public);

        let signer = RsaPrivateKeySigner::new(private_key);
        let validator = RsaPublicKeyValidator::new(decoded_public);

        let payload: &[u8] = b"steelmc signed chat message payload";
        let sig = signer.sign(&payload).expect("signing succeeds");
        assert_eq!(sig.len(), SIGNATURE_BYTES);
        assert!(
            validator
                .validate(&payload, &sig)
                .expect("validation succeeds")
        );

        let tampered: &[u8] = b"steelmc tampered chat message payload";
        assert!(
            !validator
                .validate(&tampered, &sig)
                .expect("tampered payload returns false")
        );
        assert!(
            !validator
                .validate(&payload, &[0_u8; 16])
                .expect("short signature returns false")
        );
        assert!(public_key_from_bytes(b"not-a-valid-der-key").is_err());
    }
}
