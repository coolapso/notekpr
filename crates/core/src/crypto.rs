//! Low-level cryptographic building blocks.
//!
//! Everything here is a thin, versioned wrapper around established primitives:
//!
//! * XChaCha20-Poly1305 (AEAD, 192-bit random nonces) for all symmetric encryption.
//! * HPKE (RFC 9180) base mode with HKDF-SHA256 / ChaCha20-Poly1305 for
//!   encrypting keys to a recipient public key: KEM DHKEM(X25519, HKDF-SHA256)
//!   in version 1 boxes, the hybrid `MLKEM1024-P384` (ML-KEM-1024 + P-384,
//!   draft-ietf-hpke-pq) in version 2 boxes.
//! * Ed25519 (strict verification) for signatures; ML-DSA-87 (FIPS 204) for
//!   the account keys that will take over from it.
//! * HKDF-SHA256 for key derivation and BLAKE3 (derive-key mode) for fingerprints.
//!
//! No custom primitives are defined. The only things we define are byte layouts and
//! the domain-separation strings that bind every ciphertext to its context.

use chacha20poly1305::aead::Aead;
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use hpke::{Deserializable, Kem as KemTrait, OpModeR, OpModeS, Serializable};
use sha2::Sha256;

pub type Key32 = [u8; 32];

type HpkeKem = hpke::kem::X25519HkdfSha256;
type PqKem = hpke::kem::MlKem1024P384;
type HpkeKdf = hpke::kdf::HkdfSha256;
type HpkeAead = hpke::aead::ChaCha20Poly1305;
type MlDsa = ml_dsa::MlDsa87;

/// Version byte of the symmetric envelope format.
pub const SYM_VERSION: u8 = 1;
/// Version byte of the HPKE sealed-box format (identifies the HPKE suite):
/// version 1 boxes are sealed to an X25519 key.
pub const HPKE_VERSION: u8 = 1;
/// Version byte of sealed boxes to a hybrid KEM key ([`KEM_SUITE`]). The
/// byte names the suite; another suite would get another version.
pub const HPKE_VERSION_KEM: u8 = 2;
/// The hybrid KEM's id in HPKE: `MLKEM1024-P384` (draft-ietf-hpke-pq). Named
/// in every signed statement about a KEM key.
pub const KEM_SUITE: u16 = 0x0051;
/// [`KEM_SUITE`]'s name, as `GET /info` lists it.
pub const KEM_SUITE_NAME: &str = "MLKEM1024-P384";
/// Length of a [`KEM_SUITE`] public key (ML-KEM-1024's, then P-384's
/// uncompressed point), and of an encapsulation.
pub const KEM_PUBLIC_LEN: usize = 1665;
const KEM_ENC_LEN: usize = 1665;
/// Length of an ML-DSA-87 public key and signature.
pub const ML_DSA_PUBLIC_LEN: usize = 2592;
pub const ML_DSA_SIGNATURE_LEN: usize = 4627;
/// Symmetric envelope header: version (1) + epoch (4, big endian) + nonce (24).
pub const SYM_HEADER_LEN: usize = 1 + 4 + 24;
/// Poly1305 tag length.
pub const TAG_LEN: usize = 16;
/// Per-ciphertext overhead of the symmetric envelope.
pub const SYM_OVERHEAD: usize = SYM_HEADER_LEN + TAG_LEN;

const HKDF_SALT: &[u8] = b"notekpr/v1/hkdf";
const AAD_PREFIX: &[u8] = b"notekpr/v1/aead";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CryptoError {
    #[error("decryption failed: ciphertext is corrupt, was tampered with, or the key is wrong")]
    Decrypt,
    #[error("malformed ciphertext")]
    Malformed,
    #[error("unsupported format version {0}")]
    Version(u8),
    #[error("invalid key material")]
    InvalidKey,
    #[error("invalid signature")]
    BadSignature,
    #[error("invalid recovery key")]
    BadRecoveryKey,
    #[error("no key available for epoch {0}")]
    MissingEpoch(u32),
}

pub type Result<T> = std::result::Result<T, CryptoError>;

/// What a symmetric ciphertext is used for. The purpose selects a derived subkey
/// and is bound into the associated data, so a ciphertext produced for one purpose
/// can never be accepted for another (e.g. a server cannot replay a snapshot as an
/// update, or move vault metadata into a document).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Update = 1,
    Snapshot = 2,
    VaultMeta = 3,
    Awareness = 4,
    Attachment = 5,
    KeyChain = 6,
    Prefs = 7,
    LocalCache = 8,
    Recovery = 9,
    /// A note's document key, wrapped under the vault key for vault members.
    DocKey = 10,
    /// Metadata (title) of an individually shared note.
    ObjectMeta = 11,
    /// A note's public copy, under its public link's read key
    /// (`crate::public`).
    PublicCopy = 12,
    /// One of a public copy's files, under the same key.
    PublicFile = 13,
    /// A public link's keys, sealed under its maker's account key.
    PublicLink = 14,
}

impl Purpose {
    fn label(self) -> &'static [u8] {
        match self {
            Purpose::Update => b"notekpr/v1/key/update",
            Purpose::Snapshot => b"notekpr/v1/key/snapshot",
            Purpose::VaultMeta => b"notekpr/v1/key/vault-meta",
            Purpose::Awareness => b"notekpr/v1/key/awareness",
            Purpose::Attachment => b"notekpr/v1/key/attachment",
            Purpose::KeyChain => b"notekpr/v1/key/key-chain",
            Purpose::Prefs => b"notekpr/v1/key/prefs",
            Purpose::LocalCache => b"notekpr/v1/key/local-cache",
            Purpose::Recovery => b"notekpr/v1/key/recovery",
            Purpose::DocKey => b"notekpr/v1/key/doc-key",
            Purpose::ObjectMeta => b"notekpr/v1/key/object-meta",
            Purpose::PublicCopy => b"notekpr/v1/key/public-copy",
            Purpose::PublicFile => b"notekpr/v1/key/public-file",
            Purpose::PublicLink => b"notekpr/v1/key/public-link",
        }
    }
}

/// Fill a fixed-size array from the operating system CSPRNG
/// (`crypto.getRandomValues` in browsers).
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("operating system random number generator failed");
    b
}

/// HKDF-SHA256 expansion of a 256-bit root key into a 256-bit subkey.
pub fn derive_key(root: &Key32, label: &[u8]) -> Key32 {
    let hk = Hkdf::<Sha256>::new(Some(HKDF_SALT), root);
    let mut out = [0u8; 32];
    hk.expand(label, &mut out)
        .expect("32 bytes is a valid HKDF-SHA256 output length");
    out
}

fn push_len_prefixed(buf: &mut Vec<u8>, part: &[u8]) {
    buf.extend_from_slice(&(part.len() as u32).to_be_bytes());
    buf.extend_from_slice(part);
}

fn build_aad(purpose: Purpose, header: &[u8], context: &[&[u8]]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(64);
    aad.extend_from_slice(AAD_PREFIX);
    aad.push(purpose as u8);
    aad.extend_from_slice(header);
    for part in context {
        push_len_prefixed(&mut aad, part);
    }
    aad
}

/// Encrypt `plaintext` with a subkey of `root` derived for `purpose`.
///
/// Layout: `version(1) || epoch(4, BE) || nonce(24) || ciphertext || tag(16)`.
/// The header and every `context` element (e.g. vault id, object id) are
/// authenticated as associated data.
pub fn seal_sym(
    root: &Key32,
    epoch: u32,
    purpose: Purpose,
    context: &[&[u8]],
    plaintext: &[u8],
) -> Vec<u8> {
    let key = derive_key(root, purpose.label());
    let cipher = XChaCha20Poly1305::new(&key.into());
    let nonce: [u8; 24] = random_bytes();
    let mut header = Vec::with_capacity(SYM_HEADER_LEN);
    header.push(SYM_VERSION);
    header.extend_from_slice(&epoch.to_be_bytes());
    header.extend_from_slice(&nonce);
    let aad = build_aad(purpose, &header, context);
    let ct = cipher
        .encrypt(
            &XNonce::from(nonce),
            chacha20poly1305::aead::Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .expect("XChaCha20-Poly1305 encryption cannot fail for in-memory buffers");
    let mut out = header;
    out.extend_from_slice(&ct);
    out
}

/// Read the key epoch recorded in a symmetric envelope header without decrypting it.
pub fn sym_epoch(envelope: &[u8]) -> Result<u32> {
    if envelope.len() < SYM_OVERHEAD {
        return Err(CryptoError::Malformed);
    }
    if envelope[0] != SYM_VERSION {
        return Err(CryptoError::Version(envelope[0]));
    }
    Ok(u32::from_be_bytes(envelope[1..5].try_into().unwrap()))
}

/// Decrypt and authenticate a symmetric envelope produced by [`seal_sym`].
pub fn open_sym(
    root: &Key32,
    purpose: Purpose,
    context: &[&[u8]],
    envelope: &[u8],
) -> Result<Vec<u8>> {
    sym_epoch(envelope)?;
    let (header, ct) = envelope.split_at(SYM_HEADER_LEN);
    let nonce: [u8; 24] = header[5..].try_into().unwrap();
    let key = derive_key(root, purpose.label());
    let cipher = XChaCha20Poly1305::new(&key.into());
    let aad = build_aad(purpose, header, context);
    cipher
        .decrypt(
            &XNonce::from(nonce),
            chacha20poly1305::aead::Payload { msg: ct, aad: &aad },
        )
        .map_err(|_| CryptoError::Decrypt)
}

/// Generate an X25519 key pair for HPKE. Returns `(secret, public)`.
pub fn x25519_generate() -> (Key32, Key32) {
    let (sk, pk) = HpkeKem::gen_keypair();
    (
        to_key32(sk.to_bytes().as_slice()),
        to_key32(pk.to_bytes().as_slice()),
    )
}

/// Compute the X25519 public key for a secret key.
pub fn x25519_public(secret: &Key32) -> Result<Key32> {
    let sk = <HpkeKem as KemTrait>::PrivateKey::from_bytes(secret)
        .map_err(|_| CryptoError::InvalidKey)?;
    Ok(to_key32(HpkeKem::sk_to_pk(&sk).to_bytes().as_slice()))
}

fn to_key32(b: &[u8]) -> Key32 {
    b.try_into().expect("X25519 keys are 32 bytes")
}

/// HPKE base-mode single-shot seal to `recipient_public`, an X25519 key.
///
/// Layout: `version(1) || encapsulated_key(32) || ciphertext || tag(16)`.
pub fn hpke_seal(
    recipient_public: &Key32,
    info: &[u8],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    let pk = <HpkeKem as KemTrait>::PublicKey::from_bytes(recipient_public)
        .map_err(|_| CryptoError::InvalidKey)?;
    let (enc, ct) = hpke::single_shot_seal::<HpkeAead, HpkeKdf, HpkeKem>(
        &OpModeS::Base,
        &pk,
        info,
        plaintext,
        aad,
    )
    .map_err(|_| CryptoError::InvalidKey)?;
    let mut out = Vec::with_capacity(1 + 32 + ct.len());
    out.push(HPKE_VERSION);
    out.extend_from_slice(enc.to_bytes().as_slice());
    out.extend_from_slice(&ct);
    Ok(out)
}

/// The public key of a hybrid KEM key ([`KEM_SUITE`]) whose private key is
/// `seed`: the 32-byte seed *is* the private key, as draft-irtf-cfrg-
/// concrete-hybrid-kems serializes it (not input to HPKE's `DeriveKeyPair`).
pub fn kem_public(seed: &Key32) -> Vec<u8> {
    let sk = <PqKem as KemTrait>::PrivateKey::from_bytes(seed)
        .expect("any 32 bytes are a hybrid KEM seed");
    PqKem::sk_to_pk(&sk).to_bytes().to_vec()
}

/// Refuse anything that isn't a [`KEM_SUITE`] public key.
pub fn check_kem_public(public: &[u8]) -> Result<()> {
    <PqKem as KemTrait>::PublicKey::from_bytes(public)
        .map(|_| ())
        .map_err(|_| CryptoError::InvalidKey)
}

/// HPKE base-mode single-shot seal to a hybrid KEM key ([`KEM_SUITE`]): the
/// same AEAD, KDF, `info` and `aad` as [`hpke_seal`]; HPKE binds the KEM's id
/// into its key schedule, so a box can't be opened as the other version.
///
/// Layout: `2 || encapsulation(1665) || ciphertext || tag(16)`.
pub fn hpke_seal_kem(
    recipient_public: &[u8],
    info: &[u8],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    let pk = <PqKem as KemTrait>::PublicKey::from_bytes(recipient_public)
        .map_err(|_| CryptoError::InvalidKey)?;
    let (enc, ct) = hpke::single_shot_seal::<HpkeAead, HpkeKdf, PqKem>(
        &OpModeS::Base,
        &pk,
        info,
        plaintext,
        aad,
    )
    .map_err(|_| CryptoError::InvalidKey)?;
    let mut out = Vec::with_capacity(1 + KEM_ENC_LEN + ct.len());
    out.push(HPKE_VERSION_KEM);
    out.extend_from_slice(enc.to_bytes().as_slice());
    out.extend_from_slice(&ct);
    Ok(out)
}

/// The secrets that open someone's sealed boxes: their X25519 secret
/// (version 1) and, once they have one, their hybrid KEM key's seed
/// (version 2).
#[derive(Clone, Copy)]
pub struct BoxSecrets<'a> {
    pub x25519: &'a Key32,
    pub kem: Option<&'a Key32>,
}

/// The version of a sealed box, checking its length for that version.
pub fn hpke_version(sealed: &[u8]) -> Result<u8> {
    let enc_len = match sealed.first() {
        None => return Err(CryptoError::Malformed),
        Some(&HPKE_VERSION) => 32,
        Some(&HPKE_VERSION_KEM) => KEM_ENC_LEN,
        Some(&v) => return Err(CryptoError::Version(v)),
    };
    if sealed.len() < 1 + enc_len + TAG_LEN {
        return Err(CryptoError::Malformed);
    }
    Ok(sealed[0])
}

/// Open a sealed box of either version ([`hpke_seal`], [`hpke_seal_kem`]),
/// with the recipient's key for its version.
pub fn hpke_open(
    secrets: BoxSecrets<'_>,
    info: &[u8],
    aad: &[u8],
    sealed: &[u8],
) -> Result<Vec<u8>> {
    match hpke_version(sealed)? {
        HPKE_VERSION => hpke_open_with::<HpkeKem>(secrets.x25519, 32, info, aad, sealed),
        _ => {
            let seed = secrets.kem.ok_or(CryptoError::InvalidKey)?;
            hpke_open_with::<PqKem>(seed, KEM_ENC_LEN, info, aad, sealed)
        }
    }
}

fn hpke_open_with<K: KemTrait>(
    secret: &Key32,
    enc_len: usize,
    info: &[u8],
    aad: &[u8],
    sealed: &[u8],
) -> Result<Vec<u8>> {
    let sk = K::PrivateKey::from_bytes(secret).map_err(|_| CryptoError::InvalidKey)?;
    let enc =
        K::EncappedKey::from_bytes(&sealed[1..1 + enc_len]).map_err(|_| CryptoError::Malformed)?;
    hpke::single_shot_open::<HpkeAead, HpkeKdf, K>(
        &OpModeR::Base,
        &sk,
        &enc,
        info,
        &sealed[1 + enc_len..],
        aad,
    )
    .map_err(|_| CryptoError::Decrypt)
}

/// ML-DSA-87 public key for a 32-byte seed (FIPS 204's `KeyGen_internal`).
pub fn ml_dsa_public(seed: &Key32) -> Vec<u8> {
    use ml_dsa::Keypair;
    // The seed is borrowed, never copied: a copy wouldn't be zeroed.
    ml_dsa::SigningKey::<MlDsa>::from_seed(seed.into())
        .verifying_key()
        .encode()
        .to_vec()
}

/// ML-DSA-87 signature over `msg` (hedged, empty context: statements carry
/// their own domain).
pub fn ml_dsa_sign(seed: &Key32, msg: &[u8]) -> Vec<u8> {
    let key = ml_dsa::ExpandedSigningKey::<MlDsa>::from_seed(seed.into());
    key.sign_randomized(msg, &[], &mut getrandom::SysRng)
        .expect("ML-DSA signing with an empty context and the system's random numbers")
        .encode()
        .to_vec()
}

/// ML-DSA-87 verification.
pub fn ml_dsa_verify(public: &[u8], msg: &[u8], sig: &[u8]) -> Result<()> {
    let public: &ml_dsa::EncodedVerifyingKey<MlDsa> =
        public.try_into().map_err(|_| CryptoError::InvalidKey)?;
    let sig: &ml_dsa::EncodedSignature<MlDsa> =
        sig.try_into().map_err(|_| CryptoError::BadSignature)?;
    let sig = ml_dsa::Signature::<MlDsa>::decode(sig).ok_or(CryptoError::BadSignature)?;
    if ml_dsa::VerifyingKey::<MlDsa>::decode(public).verify_with_context(msg, &[], &sig) {
        Ok(())
    } else {
        Err(CryptoError::BadSignature)
    }
}

/// Ed25519 public key for a 32-byte seed.
pub fn ed25519_public(seed: &Key32) -> Key32 {
    ed25519_dalek::SigningKey::from_bytes(seed)
        .verifying_key()
        .to_bytes()
}

/// Ed25519 signature over `msg`.
pub fn ed25519_sign(seed: &Key32, msg: &[u8]) -> [u8; 64] {
    use ed25519_dalek::Signer;
    ed25519_dalek::SigningKey::from_bytes(seed)
        .sign(msg)
        .to_bytes()
}

/// Strict Ed25519 verification (rejects malleable and small-order encodings).
pub fn ed25519_verify(public: &Key32, msg: &[u8], sig: &[u8]) -> Result<()> {
    let vk =
        ed25519_dalek::VerifyingKey::from_bytes(public).map_err(|_| CryptoError::InvalidKey)?;
    let sig: [u8; 64] = sig.try_into().map_err(|_| CryptoError::BadSignature)?;
    vk.verify_strict(msg, &ed25519_dalek::Signature::from_bytes(&sig))
        .map_err(|_| CryptoError::BadSignature)
}

/// Build a length-prefixed, domain-separated byte string. Used for every message
/// that gets signed or hashed so that fields can never be confused.
pub fn statement(domain: &str, parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    push_len_prefixed(&mut out, domain.as_bytes());
    for p in parts {
        push_len_prefixed(&mut out, p);
    }
    out
}

/// BLAKE3 derive-key-mode hash, used for fingerprints and verification codes.
pub fn kdf_hash(context: &str, material: &[u8]) -> [u8; 32] {
    blake3::derive_key(context, material)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sym_roundtrip_and_binding() {
        let key: Key32 = random_bytes();
        let ct = seal_sym(&key, 7, Purpose::Update, &[b"vault", b"obj"], b"hello");
        assert_eq!(sym_epoch(&ct).unwrap(), 7);
        assert_eq!(
            open_sym(&key, Purpose::Update, &[b"vault", b"obj"], &ct).unwrap(),
            b"hello"
        );
        // Wrong purpose, context or key fail.
        assert_eq!(
            open_sym(&key, Purpose::Snapshot, &[b"vault", b"obj"], &ct),
            Err(CryptoError::Decrypt)
        );
        assert_eq!(
            open_sym(&key, Purpose::Update, &[b"vault", b"other"], &ct),
            Err(CryptoError::Decrypt)
        );
        // Context boundaries are unambiguous.
        assert_eq!(
            open_sym(&key, Purpose::Update, &[b"vaul", b"tobj"], &ct),
            Err(CryptoError::Decrypt)
        );
        let other: Key32 = random_bytes();
        assert_eq!(
            open_sym(&other, Purpose::Update, &[b"vault", b"obj"], &ct),
            Err(CryptoError::Decrypt)
        );
        // Tampering with the epoch in the header is detected.
        let mut tampered = ct.clone();
        tampered[4] ^= 1;
        assert_eq!(
            open_sym(&key, Purpose::Update, &[b"vault", b"obj"], &tampered),
            Err(CryptoError::Decrypt)
        );
        let mut tampered = ct;
        let last = tampered.len() - 1;
        tampered[last] ^= 0x80;
        assert_eq!(
            open_sym(&key, Purpose::Update, &[b"vault", b"obj"], &tampered),
            Err(CryptoError::Decrypt)
        );
    }

    fn x25519_only(sk: &Key32) -> BoxSecrets<'_> {
        BoxSecrets {
            x25519: sk,
            kem: None,
        }
    }

    #[test]
    fn hpke_roundtrip() {
        let (sk, pk) = x25519_generate();
        assert_eq!(x25519_public(&sk).unwrap(), pk);
        let sealed = hpke_seal(&pk, b"info", b"aad", b"secret").unwrap();
        assert_eq!(hpke_version(&sealed), Ok(HPKE_VERSION));
        let open = |sk, info: &[u8], aad: &[u8]| hpke_open(x25519_only(sk), info, aad, &sealed);
        assert_eq!(open(&sk, b"info", b"aad").unwrap(), b"secret");
        assert!(open(&sk, b"info", b"other").is_err());
        assert!(open(&sk, b"other", b"aad").is_err());
        let (sk2, _) = x25519_generate();
        assert!(open(&sk2, b"info", b"aad").is_err());
        // A KEM key alongside changes nothing for version 1 boxes.
        let seed: Key32 = random_bytes();
        let both = BoxSecrets {
            x25519: &sk,
            kem: Some(&seed),
        };
        assert_eq!(
            hpke_open(both, b"info", b"aad", &sealed).unwrap(),
            b"secret"
        );
    }

    #[test]
    fn kem_boxes() {
        assert_eq!(<PqKem as KemTrait>::KEM_ID, KEM_SUITE);
        let (sk, _) = x25519_generate();
        let seed: Key32 = random_bytes();
        let pk = kem_public(&seed);
        assert_eq!(pk.len(), KEM_PUBLIC_LEN);
        check_kem_public(&pk).unwrap();
        assert!(check_kem_public(&pk[1..]).is_err());
        let sealed = hpke_seal_kem(&pk, b"info", b"aad", b"secret").unwrap();
        assert_eq!(sealed.len(), 1 + KEM_ENC_LEN + 6 + TAG_LEN);
        assert_eq!(hpke_version(&sealed), Ok(HPKE_VERSION_KEM));
        let secrets = BoxSecrets {
            x25519: &sk,
            kem: Some(&seed),
        };
        let open = |s, info: &[u8], aad: &[u8], sealed: &[u8]| hpke_open(s, info, aad, sealed);
        assert_eq!(open(secrets, b"info", b"aad", &sealed).unwrap(), b"secret");
        assert!(open(secrets, b"info", b"other", &sealed).is_err());
        assert!(open(secrets, b"other", b"aad", &sealed).is_err());
        let other: Key32 = random_bytes();
        let wrong = BoxSecrets {
            x25519: &sk,
            kem: Some(&other),
        };
        assert_eq!(
            open(wrong, b"info", b"aad", &sealed),
            Err(CryptoError::Decrypt)
        );
        // Without a KEM key, a version 2 box can't be opened at all.
        assert_eq!(
            open(x25519_only(&sk), b"info", b"aad", &sealed),
            Err(CryptoError::InvalidKey)
        );
        // Relabelled as version 1, it doesn't open either way.
        let mut as_v1 = sealed.clone();
        as_v1[0] = HPKE_VERSION;
        assert!(open(secrets, b"info", b"aad", &as_v1).is_err());
        // A version 1 box relabelled as version 2 is too short to be one.
        let (_, xpk) = x25519_generate();
        let mut v1 = hpke_seal(&xpk, b"info", b"aad", b"secret").unwrap();
        v1[0] = HPKE_VERSION_KEM;
        assert_eq!(hpke_version(&v1), Err(CryptoError::Malformed));
        assert_eq!(hpke_version(&[3, 0]), Err(CryptoError::Version(3)));
        assert_eq!(hpke_version(&[]), Err(CryptoError::Malformed));
        // Cut short anywhere, or with a byte changed, a box is refused,
        // never a panic.
        for len in 0..sealed.len() {
            assert!(open(secrets, b"info", b"aad", &sealed[..len]).is_err());
        }
        for i in (0..sealed.len()).step_by(97) {
            let mut bad = sealed.clone();
            bad[i] ^= 0x40;
            assert!(open(secrets, b"info", b"aad", &bad).is_err(), "byte {i}");
        }
    }

    #[test]
    fn ml_dsa_signatures() {
        let seed: Key32 = random_bytes();
        let pk = ml_dsa_public(&seed);
        assert_eq!(pk.len(), ML_DSA_PUBLIC_LEN);
        let sig = ml_dsa_sign(&seed, b"msg");
        assert_eq!(sig.len(), ML_DSA_SIGNATURE_LEN);
        ml_dsa_verify(&pk, b"msg", &sig).unwrap();
        // Hedged: another signature each time, each valid.
        let again = ml_dsa_sign(&seed, b"msg");
        assert_ne!(sig, again);
        ml_dsa_verify(&pk, b"msg", &again).unwrap();
        assert_eq!(
            ml_dsa_verify(&pk, b"msh", &sig),
            Err(CryptoError::BadSignature)
        );
        assert_eq!(
            ml_dsa_verify(&ml_dsa_public(&random_bytes()), b"msg", &sig),
            Err(CryptoError::BadSignature)
        );
        assert!(ml_dsa_verify(&pk, b"msg", &sig[1..]).is_err());
        assert!(ml_dsa_verify(&pk[1..], b"msg", &sig).is_err());
    }

    /// Keys derived from a seed, and boxes already stored, must never change:
    /// accounts derive their keys from their secret, and old boxes stay.
    #[test]
    fn fixed_vectors() {
        let seed = [7u8; 32];
        let hash = |b: &[u8]| data_encoding::HEXLOWER.encode(blake3::hash(b).as_bytes());
        assert_eq!(
            hash(&kem_public(&seed)),
            "f3f02791df025df7e11e22289423b212a59d6e6574037b262fcacc37f59d1fdd"
        );
        assert_eq!(
            hash(&ml_dsa_public(&seed)),
            "a0d56642299d27b57f6dfea55da9fedd68d6e11fff14e775c01ce260a13dae93"
        );
        let sealed = fixture(include_str!("../tests/fixtures/box-v2.hex"));
        let secrets = BoxSecrets {
            x25519: &[1u8; 32],
            kem: Some(&seed),
        };
        assert_eq!(
            hpke_open(secrets, b"notekpr fixture", b"aad", &sealed).unwrap(),
            b"a version 2 box"
        );
        // A signature made once keeps verifying.
        let sig = fixture(include_str!("../tests/fixtures/ml-dsa-87.hex"));
        ml_dsa_verify(&ml_dsa_public(&seed), b"a signed statement", &sig).unwrap();
    }

    fn fixture(hex: &str) -> Vec<u8> {
        let hex: String = hex.split_whitespace().collect();
        data_encoding::HEXLOWER.decode(hex.as_bytes()).unwrap()
    }

    /// How the files in `tests/fixtures` were made (`cargo test -p
    /// notekpr-core make_fixtures -- --ignored --nocapture`).
    #[test]
    #[ignore = "prints new fixtures for tests/fixtures"]
    fn make_fixtures() {
        let seed = [7u8; 32];
        let pk = kem_public(&seed);
        let sealed = hpke_seal_kem(&pk, b"notekpr fixture", b"aad", b"a version 2 box").unwrap();
        println!("box-v2 {}", data_encoding::HEXLOWER.encode(&sealed));
        let sig = ml_dsa_sign(&seed, b"a signed statement");
        println!("ml-dsa-87 {}", data_encoding::HEXLOWER.encode(&sig));
    }
}
