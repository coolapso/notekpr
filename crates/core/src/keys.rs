//! Key hierarchy.
//!
//! ```text
//!   Recovery key (random 256 bit, shown once) ─┐
//!   Device key (X25519 + KEM, one per device) ─┼─ wrap ─▶ Account secret
//!                                              │           ├─ X25519 encryption key  ─ receives vault keys (version 1 boxes)
//!                                              │           ├─ Ed25519 signing key   ─ signs own public key,
//!                                              │           │                          device approvals
//!                                              │           └─ symmetric key          ─ private prefs, and derives:
//!                                              │                ├─ KEM key (ML-KEM-1024 + P-384) ─ receives vault keys (version 2)
//!                                              │                └─ ML-DSA-87 key ─ signs the KEM key
//!   Account public key ─ HPKE ─▶ Vault key epoch N (random 256 bit, one per vault per rotation)
//!                                   ├─ HKDF subkeys per purpose (updates, snapshots, meta, ...)
//!                                   └─ key chain: epoch N encrypts epoch N-1
//! ```
//!
//! The server only ever stores public keys and ciphertexts of this hierarchy.

use std::collections::BTreeMap;

use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::crypto::{self, CryptoError, Key32, Purpose, Result};

const ACCOUNT_SECRET_VERSION: u8 = 1;
const INFO_ACCOUNT_TO_DEVICE: &[u8] = b"notekpr/v1/hpke/account-to-device";
const INFO_VAULT_KEY: &[u8] = b"notekpr/v1/hpke/vault-key";
/// The account's KEM key's seed is `kdf_hash(KEM_SEED_CONTEXT, sym)`, its
/// ML-DSA key's `kdf_hash(ML_DSA_SEED_CONTEXT, sym)`: fixed for good, or
/// accounts lose their keys. `sym` because no public key gives it away.
const KEM_SEED_CONTEXT: &str = "notekpr v1 account kem seed MLKEM1024-P384";
const ML_DSA_SEED_CONTEXT: &str = "notekpr v1 account ml-dsa seed ML-DSA-87";
/// The ML-DSA key's parameter set, named in what introduces it.
pub const ML_DSA_ALG: &str = "ML-DSA-87";

/// A 32-byte private key seed, zeroed when dropped.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Seed(pub Key32);

/// A user's (or agent's) long-term secret key material.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct AccountSecret {
    pub enc_secret: Key32,
    pub sign_secret: Key32,
    pub sym: Key32,
}

/// Public half of an account key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountPublic {
    pub enc_public: Key32,
    pub sign_public: Key32,
}

impl AccountSecret {
    pub fn generate() -> Self {
        let (enc_secret, _) = crypto::x25519_generate();
        AccountSecret {
            enc_secret,
            sign_secret: crypto::random_bytes(),
            sym: crypto::random_bytes(),
        }
    }

    pub fn public(&self) -> AccountPublic {
        AccountPublic {
            enc_public: crypto::x25519_public(&self.enc_secret).expect("valid X25519 secret"),
            sign_public: crypto::ed25519_public(&self.sign_secret),
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(97);
        v.push(ACCOUNT_SECRET_VERSION);
        v.extend_from_slice(&self.enc_secret);
        v.extend_from_slice(&self.sign_secret);
        v.extend_from_slice(&self.sym);
        v
    }

    pub fn from_bytes(b: &[u8]) -> Result<Self> {
        if b.len() != 97 {
            return Err(CryptoError::Malformed);
        }
        if b[0] != ACCOUNT_SECRET_VERSION {
            return Err(CryptoError::Version(b[0]));
        }
        Ok(AccountSecret {
            enc_secret: b[1..33].try_into().unwrap(),
            sign_secret: b[33..65].try_into().unwrap(),
            sym: b[65..97].try_into().unwrap(),
        })
    }

    pub fn sign(&self, msg: &[u8]) -> [u8; 64] {
        crypto::ed25519_sign(&self.sign_secret, msg)
    }

    /// The seed of the account's KEM key ([`crypto::KEM_SUITE`]).
    pub fn kem_seed(&self) -> Seed {
        Seed(crypto::kdf_hash(KEM_SEED_CONTEXT, &self.sym))
    }

    /// The seed of the account's ML-DSA-87 key.
    pub fn ml_dsa_seed(&self) -> Seed {
        Seed(crypto::kdf_hash(ML_DSA_SEED_CONTEXT, &self.sym))
    }

    /// The account's post-quantum public keys.
    pub fn pq_public(&self) -> AccountPq {
        AccountPq {
            kem_suite: crypto::KEM_SUITE,
            kem_public: crypto::kem_public(&self.kem_seed().0),
            ml_dsa_public: crypto::ml_dsa_public(&self.ml_dsa_seed().0),
        }
    }

    /// [`Self::pq_public`] with the signatures that introduce it.
    pub fn sign_pq_keys(&self, user_id: &str) -> SignedAccountPq {
        let keys = self.pq_public();
        let ml_dsa = self.ml_dsa_seed();
        let introduce = ml_dsa_key_statement(user_id, &keys.ml_dsa_public);
        let kem = account_kem_statement(user_id, keys.kem_suite, &keys.kem_public);
        SignedAccountPq {
            ml_dsa_by_ed25519: self.sign(&introduce).to_vec(),
            ml_dsa_by_ml_dsa: crypto::ml_dsa_sign(&ml_dsa.0, &introduce),
            kem_by_ed25519: self.sign(&kem).to_vec(),
            kem_by_ml_dsa: crypto::ml_dsa_sign(&ml_dsa.0, &kem),
            keys,
        }
    }

    /// Open a box sealed to this account, of either version.
    fn open_box(&self, info: &[u8], aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
        let kem = self.kem_seed();
        crypto::hpke_open(
            crypto::BoxSecrets {
                x25519: &self.enc_secret,
                kem: Some(&kem.0),
            },
            info,
            aad,
            sealed,
        )
    }

    /// Self-signature binding this account's public keys to its user id.
    pub fn sign_account_key(&self, user_id: &str, key_version: u32) -> [u8; 64] {
        self.sign(&account_key_statement(user_id, key_version, &self.public()))
    }

    /// Signature authorising a device to receive this account's secret.
    pub fn sign_device_approval(
        &self,
        user_id: &str,
        device_id: &str,
        device_public: &Key32,
    ) -> [u8; 64] {
        self.sign(&device_approval_statement(
            user_id,
            device_id,
            device_public,
        ))
    }

    /// [`sign_device_approval`](Self::sign_device_approval) for a device
    /// with a KEM key, which the signature covers too.
    pub fn sign_device_approval_v2(
        &self,
        user_id: &str,
        device_id: &str,
        device_public: &Key32,
        device_kem_public: &[u8],
    ) -> [u8; 64] {
        self.sign(&device_approval_statement_v2(
            user_id,
            device_id,
            device_public,
            crypto::KEM_SUITE,
            device_kem_public,
        ))
    }

    /// Signature authorising replacement of the recovery envelope.
    pub fn sign_recovery_update(&self, user_id: &str, envelope: &[u8]) -> [u8; 64] {
        self.sign(&recovery_update_statement(user_id, envelope))
    }

    /// [`sign_recovery_update`](Self::sign_recovery_update) covering a
    /// version the server only lets go up, so an older update (for a
    /// recovery key since replaced) can't be replayed [S-L8].
    pub fn sign_recovery_update_v2(
        &self,
        user_id: &str,
        version: u64,
        envelope: &[u8],
    ) -> [u8; 64] {
        self.sign(&recovery_update_statement_v2(user_id, version, envelope))
    }

    /// Encrypt private per-user data (preferences, favourites, TOFU pins).
    pub fn seal_private(&self, user_id: &str, plaintext: &[u8]) -> Vec<u8> {
        crypto::seal_sym(
            &self.sym,
            0,
            Purpose::Prefs,
            &[user_id.as_bytes()],
            plaintext,
        )
    }

    pub fn open_private(&self, user_id: &str, ciphertext: &[u8]) -> Result<Vec<u8>> {
        crypto::open_sym(&self.sym, Purpose::Prefs, &[user_id.as_bytes()], ciphertext)
    }
}

impl AccountPublic {
    /// Short human-comparable fingerprint (128 bits, hex, grouped) of the public keys.
    /// Users compare these out-of-band to rule out a server substituting keys.
    pub fn fingerprint(&self) -> String {
        let mut m = Vec::with_capacity(64);
        m.extend_from_slice(&self.sign_public);
        m.extend_from_slice(&self.enc_public);
        let h = crypto::kdf_hash("notekpr v1 account fingerprint", &m);
        let hex = data_encoding::HEXUPPER.encode(&h[..16]);
        hex.as_bytes()
            .chunks(4)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Verify the account's self-signature.
    pub fn verify(&self, user_id: &str, key_version: u32, signature: &[u8]) -> Result<()> {
        crypto::ed25519_verify(
            &self.sign_public,
            &account_key_statement(user_id, key_version, self),
            signature,
        )
    }

    /// The checks below take a second half (#79): with `ml_dsa`, the
    /// account's ML-DSA key, the signature counts only with both
    /// ([`verify_hybrid`]); without, Ed25519 alone.
    pub fn verify_recovery_update(
        &self,
        user_id: &str,
        envelope: &[u8],
        ml_dsa: Option<&[u8]>,
        signature: &[u8],
        pq_signature: Option<&[u8]>,
    ) -> Result<()> {
        verify_hybrid(
            self,
            ml_dsa,
            &recovery_update_statement(user_id, envelope),
            signature,
            pq_signature,
        )
    }

    pub fn verify_recovery_update_v2(
        &self,
        user_id: &str,
        version: u64,
        envelope: &[u8],
        ml_dsa: Option<&[u8]>,
        signature: &[u8],
        pq_signature: Option<&[u8]>,
    ) -> Result<()> {
        verify_hybrid(
            self,
            ml_dsa,
            &recovery_update_statement_v2(user_id, version, envelope),
            signature,
            pq_signature,
        )
    }

    pub fn verify_device_approval(
        &self,
        user_id: &str,
        device_id: &str,
        device_public: &Key32,
        ml_dsa: Option<&[u8]>,
        signature: &[u8],
        pq_signature: Option<&[u8]>,
    ) -> Result<()> {
        verify_hybrid(
            self,
            ml_dsa,
            &device_approval_statement(user_id, device_id, device_public),
            signature,
            pq_signature,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn verify_device_approval_v2(
        &self,
        user_id: &str,
        device_id: &str,
        device_public: &Key32,
        device_kem_public: &[u8],
        ml_dsa: Option<&[u8]>,
        signature: &[u8],
        pq_signature: Option<&[u8]>,
    ) -> Result<()> {
        verify_hybrid(
            self,
            ml_dsa,
            &device_approval_statement_v2(
                user_id,
                device_id,
                device_public,
                crypto::KEM_SUITE,
                device_kem_public,
            ),
            signature,
            pq_signature,
        )
    }
}

/// An account's post-quantum public keys (#77, #78): its KEM key, which
/// receives keys in version 2 boxes, and its ML-DSA-87 key. Both are derived
/// from the account secret ([`AccountSecret::pq_public`]); they're served
/// apart from the account key, and don't change its fingerprint. The
/// membership log carries them too (#79, `memberlog::LogMember::pq`).
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AccountPq {
    pub kem_suite: u16,
    #[serde(with = "crate::b64")]
    pub kem_public: Vec<u8>,
    #[serde(with = "crate::b64")]
    pub ml_dsa_public: Vec<u8>,
}

impl AccountPq {
    /// Refuse keys that aren't well formed, or of a suite this release
    /// doesn't know.
    pub fn check(&self) -> Result<()> {
        if self.kem_suite != crypto::KEM_SUITE
            || self.ml_dsa_public.len() != crypto::ML_DSA_PUBLIC_LEN
        {
            return Err(CryptoError::InvalidKey);
        }
        crypto::check_kem_public(&self.kem_public)
    }

    /// What apps pin for the person (in their preferences, beside the
    /// account keys' fingerprints): a hash over both keys. A different one
    /// later is refused like a changed key.
    pub fn pin(&self) -> String {
        let m = crypto::statement(
            "notekpr/v1/pq-pin",
            &[
                &self.kem_suite.to_be_bytes(),
                &self.kem_public,
                ML_DSA_ALG.as_bytes(),
                &self.ml_dsa_public,
            ],
        );
        data_encoding::HEXLOWER.encode(&crypto::kdf_hash("notekpr v1 post-quantum keys pin", &m))
    }
}

/// [`AccountPq`] with the signatures that introduce it: the account's
/// Ed25519 key's, which vouches for it, and the ML-DSA key's own, over both
/// of its statements.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedAccountPq {
    pub keys: AccountPq,
    /// Ed25519 over [`ml_dsa_key_statement`].
    pub ml_dsa_by_ed25519: Vec<u8>,
    /// ML-DSA over [`ml_dsa_key_statement`]: its holder made it.
    pub ml_dsa_by_ml_dsa: Vec<u8>,
    /// Ed25519 over [`account_kem_statement`].
    pub kem_by_ed25519: Vec<u8>,
    /// ML-DSA over [`account_kem_statement`].
    pub kem_by_ml_dsa: Vec<u8>,
}

impl SignedAccountPq {
    /// Check every signature, the Ed25519 ones with `account`'s key (the
    /// pinned one), and that the keys are well formed and of a known suite.
    pub fn verify(&self, user_id: &str, account: &AccountPublic) -> Result<&AccountPq> {
        let k = &self.keys;
        k.check()?;
        let introduce = ml_dsa_key_statement(user_id, &k.ml_dsa_public);
        crypto::ed25519_verify(&account.sign_public, &introduce, &self.ml_dsa_by_ed25519)?;
        crypto::ml_dsa_verify(&k.ml_dsa_public, &introduce, &self.ml_dsa_by_ml_dsa)?;
        let kem = account_kem_statement(user_id, k.kem_suite, &k.kem_public);
        crypto::ed25519_verify(&account.sign_public, &kem, &self.kem_by_ed25519)?;
        crypto::ml_dsa_verify(&k.ml_dsa_public, &kem, &self.kem_by_ml_dsa)?;
        Ok(k)
    }
}

/// A hybrid signature (#79): Ed25519 by the account's key, as everywhere,
/// and ML-DSA-87 by its ML-DSA key over the same statement. Kept as two
/// fields wherever it goes (`signature`, `pq_signature`), so that what reads
/// a 64-byte signature stays as it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HybridSignature {
    /// Ed25519, 64 bytes.
    pub signature: Vec<u8>,
    /// ML-DSA-87, [`crypto::ML_DSA_SIGNATURE_LEN`] bytes.
    pub pq_signature: Vec<u8>,
}

impl AccountSecret {
    /// Both halves of a hybrid signature over `statement`.
    pub fn sign_hybrid(&self, statement: &[u8]) -> HybridSignature {
        HybridSignature {
            signature: self.sign(statement).to_vec(),
            pq_signature: crypto::ml_dsa_sign(&self.ml_dsa_seed().0, statement),
        }
    }
}

/// Check a signature by `account` over `statement`, the one rule for every
/// hybrid signature (#79): if the verifier knows the signer's ML-DSA key
/// (`ml_dsa`), it counts only with both halves; if it doesn't, Ed25519
/// alone, as before (and a second half, which nothing could check, is left
/// to the caller: where the signer's keys are known from what's signed,
/// such as the membership log, one that shouldn't be there is refused).
pub fn verify_hybrid(
    account: &AccountPublic,
    ml_dsa: Option<&[u8]>,
    statement: &[u8],
    signature: &[u8],
    pq_signature: Option<&[u8]>,
) -> Result<()> {
    crypto::ed25519_verify(&account.sign_public, statement, signature)?;
    if let Some(key) = ml_dsa {
        let pq = pq_signature.ok_or(CryptoError::BadSignature)?;
        crypto::ml_dsa_verify(key, statement, pq)?;
    }
    Ok(())
}

/// What introduces an account's ML-DSA key (signed by its Ed25519 key and
/// by the ML-DSA key itself).
pub fn ml_dsa_key_statement(user_id: &str, ml_dsa_public: &[u8]) -> Vec<u8> {
    crypto::statement(
        "notekpr/v1/sig/account-ml-dsa",
        &[user_id.as_bytes(), ML_DSA_ALG.as_bytes(), ml_dsa_public],
    )
}

/// What binds an account's KEM key to it (signed by its Ed25519 key and by
/// its ML-DSA key).
pub fn account_kem_statement(user_id: &str, suite: u16, kem_public: &[u8]) -> Vec<u8> {
    crypto::statement(
        "notekpr/v1/sig/account-kem",
        &[user_id.as_bytes(), &suite.to_be_bytes(), kem_public],
    )
}

pub fn device_approval_statement_v2(
    user_id: &str,
    device_id: &str,
    device_public: &Key32,
    suite: u16,
    device_kem_public: &[u8],
) -> Vec<u8> {
    crypto::statement(
        "notekpr/v1/sig/device-approval-v2",
        &[
            user_id.as_bytes(),
            device_id.as_bytes(),
            device_public,
            &suite.to_be_bytes(),
            device_kem_public,
        ],
    )
}

/// Whom a key is sealed to: an X25519 key (version 1 boxes) or a KEM key
/// ([`crypto::KEM_SUITE`], version 2), always one checked first (signed and
/// pinned).
#[derive(Clone, Copy, Debug)]
pub enum Recipient<'a> {
    X25519(&'a Key32),
    Kem(&'a [u8]),
}

impl Recipient<'_> {
    fn seal(self, info: &[u8], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
        match self {
            Recipient::X25519(public) => crypto::hpke_seal(public, info, aad, plaintext),
            Recipient::Kem(public) => crypto::hpke_seal_kem(public, info, aad, plaintext),
        }
    }
}

pub fn recovery_update_statement(user_id: &str, envelope: &[u8]) -> Vec<u8> {
    crypto::statement(
        "notekpr/v1/sig/recovery-update",
        &[user_id.as_bytes(), envelope],
    )
}

pub fn recovery_update_statement_v2(user_id: &str, version: u64, envelope: &[u8]) -> Vec<u8> {
    crypto::statement(
        "notekpr/v1/sig/recovery-update-v2",
        &[user_id.as_bytes(), &version.to_be_bytes(), envelope],
    )
}

pub fn account_key_statement(user_id: &str, key_version: u32, public: &AccountPublic) -> Vec<u8> {
    crypto::statement(
        "notekpr/v1/sig/account-key",
        &[
            user_id.as_bytes(),
            &key_version.to_be_bytes(),
            &public.enc_public,
            &public.sign_public,
        ],
    )
}

pub fn device_approval_statement(user_id: &str, device_id: &str, device_public: &Key32) -> Vec<u8> {
    crypto::statement(
        "notekpr/v1/sig/device-approval",
        &[user_id.as_bytes(), device_id.as_bytes(), device_public],
    )
}

/// Per-device keys: an X25519 key pair and, on devices made or upgraded
/// since #77, a KEM key ([`crypto::KEM_SUITE`]) from a random seed. The
/// secrets never leave the device.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct DeviceKey {
    pub secret: Key32,
    #[zeroize(skip)]
    pub public: Key32,
    pub kem: Option<DeviceKem>,
}

/// A device's KEM key: its seed (the private key) and public key.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct DeviceKem {
    pub seed: Key32,
    #[zeroize(skip)]
    pub public: Vec<u8>,
}

impl DeviceKem {
    pub fn generate() -> Self {
        Self::from_seed(crypto::random_bytes())
    }

    pub fn from_seed(seed: Key32) -> Self {
        DeviceKem {
            public: crypto::kem_public(&seed),
            seed,
        }
    }
}

impl DeviceKey {
    /// A new device's keys, with a KEM key.
    pub fn generate() -> Self {
        let (secret, public) = crypto::x25519_generate();
        DeviceKey {
            secret,
            public,
            kem: Some(DeviceKem::generate()),
        }
    }

    /// A device's keys from its X25519 secret alone (a device without a KEM
    /// key yet).
    pub fn from_secret(secret: Key32) -> Result<Self> {
        Self::from_secrets(secret, None)
    }

    /// A device's keys from its stored secrets (`kem_seed`: absent on
    /// devices made before #77 that haven't upgraded).
    pub fn from_secrets(secret: Key32, kem_seed: Option<Key32>) -> Result<Self> {
        let public = crypto::x25519_public(&secret)?;
        Ok(DeviceKey {
            secret,
            public,
            kem: kem_seed.map(DeviceKem::from_seed),
        })
    }

    /// The device's KEM public key, if it has one.
    pub fn kem_public(&self) -> Option<&[u8]> {
        self.kem.as_ref().map(|k| k.public.as_slice())
    }

    /// Whom to seal the account secret to: the KEM key if the device has one.
    pub fn recipient(&self) -> Recipient<'_> {
        match &self.kem {
            Some(k) => Recipient::Kem(&k.public),
            None => Recipient::X25519(&self.public),
        }
    }

    pub fn unwrap_account(
        &self,
        sealed: &[u8],
        user_id: &str,
        device_id: &str,
    ) -> Result<AccountSecret> {
        let aad = crypto::statement("aad", &[user_id.as_bytes(), device_id.as_bytes()]);
        let secrets = crypto::BoxSecrets {
            x25519: &self.secret,
            kem: self.kem.as_ref().map(|k| &k.seed),
        };
        let mut pt = crypto::hpke_open(secrets, INFO_ACCOUNT_TO_DEVICE, &aad, sealed)?;
        let res = AccountSecret::from_bytes(&pt);
        pt.zeroize();
        res
    }
}

/// Encrypt the account secret to a (verified) device key.
pub fn wrap_account_for_device(
    account: &AccountSecret,
    device: Recipient<'_>,
    user_id: &str,
    device_id: &str,
) -> Result<Vec<u8>> {
    let aad = crypto::statement("aad", &[user_id.as_bytes(), device_id.as_bytes()]);
    let mut pt = account.to_bytes();
    let res = device.seal(INFO_ACCOUNT_TO_DEVICE, &aad, &pt);
    pt.zeroize();
    res
}

/// Code shown on both the new device and the approving device. The user checks
/// they match before approving, which defeats a server that substitutes its
/// own device key — or, towards the new device, its own account key (whose
/// secret it could then send instead of the real one): the new device computes
/// the code from the account key it expects, the approving device from its own.
/// 60 bits makes grinding a colliding key during the approval window
/// impractical.
///
/// A device with a KEM key gets a code covering it too (`device-code-v3`):
/// otherwise a server could swap only that key, and the approving app would
/// seal the account secret to the server's key under an unchanged code.
pub fn device_verification_code(
    user_id: &str,
    device_id: &str,
    device_public: &Key32,
    device_kem_public: Option<&[u8]>,
    account: &AccountPublic,
) -> String {
    let m = match device_kem_public {
        None => crypto::statement(
            "device-code-v2",
            &[
                user_id.as_bytes(),
                device_id.as_bytes(),
                device_public,
                &account.sign_public,
                &account.enc_public,
            ],
        ),
        Some(kem) => crypto::statement(
            "device-code-v3",
            &[
                user_id.as_bytes(),
                device_id.as_bytes(),
                device_public,
                &crypto::KEM_SUITE.to_be_bytes(),
                kem,
                &account.sign_public,
                &account.enc_public,
            ],
        ),
    };
    let h = crypto::kdf_hash("notekpr v1 device verification code", &m);
    // 60 bits -> 12 base32 characters.
    let s = data_encoding::BASE32_NOPAD.encode(&h[..8]);
    let s = &s[..12];
    format!("{}-{}-{}", &s[0..4], &s[4..8], &s[8..12])
}

/// The code an app shows while someone signs it in through the system
/// browser, which the server's page shows too before the browser goes back
/// to the app (protocol.md §3, "Apps"): both derive it from the sign-in's
/// PKCE challenge, so a sign-in someone else started — with their own
/// challenge — shows a code the person's app isn't showing. 40 bits, as
/// `ABCD-EFGH`.
pub fn app_sign_in_code(code_challenge: &str) -> String {
    let h = crypto::kdf_hash("notekpr v1 app sign-in code", code_challenge.as_bytes());
    let s = data_encoding::BASE32_NOPAD.encode(&h[..5]);
    format!("{}-{}", &s[0..4], &s[4..8])
}

/// High-entropy recovery key. Shown once at setup; wraps the account secret.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct RecoveryKey(pub Key32);

impl RecoveryKey {
    pub fn generate() -> Self {
        RecoveryKey(crypto::random_bytes())
    }

    /// Human-friendly encoding: base32 of key || 2-byte checksum, groups of 5.
    pub fn to_display(&self) -> String {
        let mut b = self.0.to_vec();
        b.extend_from_slice(&checksum(&self.0));
        let s = data_encoding::BASE32_NOPAD.encode(&b);
        b.zeroize();
        s.as_bytes()
            .chunks(5)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect::<Vec<_>>()
            .join("-")
    }

    /// Parse a recovery key, ignoring case, whitespace and dashes and tolerating
    /// common look-alike characters.
    pub fn parse(input: &str) -> Result<Self> {
        let cleaned: String = input
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .map(|c| match c.to_ascii_uppercase() {
                '0' => 'O',
                '1' => 'I',
                '8' => 'B',
                c => c,
            })
            .collect();
        let bytes = data_encoding::BASE32_NOPAD
            .decode(cleaned.as_bytes())
            .map_err(|_| CryptoError::BadRecoveryKey)?;
        if bytes.len() != 34 {
            return Err(CryptoError::BadRecoveryKey);
        }
        let key: Key32 = bytes[..32].try_into().unwrap();
        if checksum(&key) != bytes[32..34] {
            return Err(CryptoError::BadRecoveryKey);
        }
        Ok(RecoveryKey(key))
    }

    pub fn wrap_account(&self, account: &AccountSecret, user_id: &str) -> Vec<u8> {
        let mut pt = account.to_bytes();
        let ct = crypto::seal_sym(&self.0, 0, Purpose::Recovery, &[user_id.as_bytes()], &pt);
        pt.zeroize();
        ct
    }

    pub fn unwrap_account(&self, envelope: &[u8], user_id: &str) -> Result<AccountSecret> {
        let mut pt = crypto::open_sym(&self.0, Purpose::Recovery, &[user_id.as_bytes()], envelope)?;
        let res = AccountSecret::from_bytes(&pt);
        pt.zeroize();
        res
    }
}

fn checksum(key: &Key32) -> [u8; 2] {
    let h = crypto::kdf_hash("notekpr v1 recovery checksum", key);
    [h[0], h[1]]
}

/// Symmetric key of one vault epoch.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct VaultKey(pub Key32);

impl VaultKey {
    pub fn generate() -> Self {
        VaultKey(crypto::random_bytes())
    }
}

fn vault_key_aad(vault_id: &str, epoch: u32, user_id: &str) -> Vec<u8> {
    crypto::statement(
        "aad",
        &[
            vault_id.as_bytes(),
            &epoch.to_be_bytes(),
            user_id.as_bytes(),
        ],
    )
}

/// Encrypt a vault key (or a note's key, with its [`object_scope`] as
/// `vault_id`) to a member's account key.
pub fn wrap_vault_key(
    key: &VaultKey,
    vault_id: &str,
    epoch: u32,
    recipient_user_id: &str,
    recipient: Recipient<'_>,
) -> Result<Vec<u8>> {
    recipient.seal(
        INFO_VAULT_KEY,
        &vault_key_aad(vault_id, epoch, recipient_user_id),
        &key.0,
    )
}

pub fn unwrap_vault_key(
    account: &AccountSecret,
    sealed: &[u8],
    vault_id: &str,
    epoch: u32,
    user_id: &str,
) -> Result<VaultKey> {
    let mut pt = account.open_box(
        INFO_VAULT_KEY,
        &vault_key_aad(vault_id, epoch, user_id),
        sealed,
    )?;
    let key: Key32 = pt
        .as_slice()
        .try_into()
        .map_err(|_| CryptoError::Malformed)?;
    pt.zeroize();
    Ok(VaultKey(key))
}

/// All known epochs of one vault's key.
#[derive(Clone)]
pub struct VaultKeyring {
    vault_id: String,
    keys: BTreeMap<u32, VaultKey>,
}

impl VaultKeyring {
    pub fn new(vault_id: impl Into<String>) -> Self {
        VaultKeyring {
            vault_id: vault_id.into(),
            keys: BTreeMap::new(),
        }
    }

    pub fn vault_id(&self) -> &str {
        &self.vault_id
    }

    pub fn insert(&mut self, epoch: u32, key: VaultKey) {
        self.keys.insert(epoch, key);
    }

    pub fn get(&self, epoch: u32) -> Option<&VaultKey> {
        self.keys.get(&epoch)
    }

    pub fn current_epoch(&self) -> Option<u32> {
        self.keys.keys().next_back().copied()
    }

    pub fn current(&self) -> Option<(u32, &VaultKey)> {
        self.keys.iter().next_back().map(|(e, k)| (*e, k))
    }

    pub fn epochs(&self) -> impl Iterator<Item = u32> + '_ {
        self.keys.keys().copied()
    }

    /// Recover older epochs by walking the key chain backwards from the newest key we hold.
    /// `chain` maps epoch N to the encryption of epoch N-1's key under epoch N.
    pub fn fill_from_chain(&mut self, chain: &BTreeMap<u32, Vec<u8>>) -> Result<()> {
        let ctx = self.vault_id.clone();
        self.fill_from_chain_with(chain, &ctx)
    }

    /// Like [`fill_from_chain`](Self::fill_from_chain) with an explicit link
    /// context (document keys use [`object_scope`]).
    pub fn fill_from_chain_with(
        &mut self,
        chain: &BTreeMap<u32, Vec<u8>>,
        context: &str,
    ) -> Result<()> {
        let Some(mut epoch) = self.current_epoch() else {
            return Ok(());
        };
        // Vault epochs start at 1, document key epochs at DOC_EPOCH_BIT | 1.
        let floor = (epoch & DOC_EPOCH_BIT) | 1;
        while epoch > floor {
            if !self.keys.contains_key(&(epoch - 1)) {
                let Some(link) = chain.get(&epoch) else { break };
                let newer = self
                    .keys
                    .get(&epoch)
                    .expect("walking from known key")
                    .clone();
                let older = decrypt_chain_link(&newer, epoch, link, context)?;
                self.keys.insert(epoch - 1, older);
            }
            epoch -= 1;
        }
        Ok(())
    }

    pub fn encrypt(&self, purpose: Purpose, object_id: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
        let (epoch, key) = self.current().ok_or(CryptoError::MissingEpoch(0))?;
        Ok(crypto::seal_sym(
            &key.0,
            epoch,
            purpose,
            &[self.vault_id.as_bytes(), object_id.as_bytes()],
            plaintext,
        ))
    }

    pub fn decrypt(&self, purpose: Purpose, object_id: &str, ciphertext: &[u8]) -> Result<Vec<u8>> {
        let epoch = crypto::sym_epoch(ciphertext)?;
        let key = self
            .keys
            .get(&epoch)
            .ok_or(CryptoError::MissingEpoch(epoch))?;
        crypto::open_sym(
            &key.0,
            purpose,
            &[self.vault_id.as_bytes(), object_id.as_bytes()],
            ciphertext,
        )
    }

    /// Vault metadata (name, description) is bound to the vault only.
    pub fn encrypt_meta(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        self.encrypt(Purpose::VaultMeta, "", plaintext)
    }

    pub fn decrypt_meta(&self, ciphertext: &[u8]) -> Result<Vec<u8>> {
        self.decrypt(Purpose::VaultMeta, "", ciphertext)
    }
}

/// Epochs of document keys (individually shared notes) have the top bit set,
/// so they can never be confused with vault key epochs. The epoch is part of
/// every ciphertext header and authenticated.
pub const DOC_EPOCH_BIT: u32 = 0x8000_0000;

pub fn is_doc_epoch(epoch: u32) -> bool {
    epoch & DOC_EPOCH_BIT != 0
}

/// First epoch of a document key.
pub const FIRST_DOC_EPOCH: u32 = DOC_EPOCH_BIT | 1;

/// Context used for wrapping and chaining a note's document key: binds the
/// key material to one note of one vault.
pub fn object_scope(vault_id: &str, object_id: &str) -> String {
    format!("{vault_id}/{object_id}")
}

/// Wrap a note's document key under the vault's current key, for vault members.
pub fn wrap_doc_key_for_vault(
    vault_ring: &VaultKeyring,
    object_id: &str,
    epoch: u32,
    doc_key: &VaultKey,
) -> Result<Vec<u8>> {
    let (vault_epoch, vk) = vault_ring.current().ok_or(CryptoError::MissingEpoch(0))?;
    Ok(crypto::seal_sym(
        &vk.0,
        vault_epoch,
        Purpose::DocKey,
        &[
            vault_ring.vault_id().as_bytes(),
            object_id.as_bytes(),
            &epoch.to_be_bytes(),
        ],
        &doc_key.0,
    ))
}

pub fn unwrap_doc_key_for_vault(
    vault_ring: &VaultKeyring,
    object_id: &str,
    epoch: u32,
    envelope: &[u8],
) -> Result<VaultKey> {
    let vault_epoch = crypto::sym_epoch(envelope)?;
    let vk = vault_ring
        .get(vault_epoch)
        .ok_or(CryptoError::MissingEpoch(vault_epoch))?;
    let mut pt = crypto::open_sym(
        &vk.0,
        Purpose::DocKey,
        &[
            vault_ring.vault_id().as_bytes(),
            object_id.as_bytes(),
            &epoch.to_be_bytes(),
        ],
        envelope,
    )?;
    let key: Key32 = pt
        .as_slice()
        .try_into()
        .map_err(|_| CryptoError::Malformed)?;
    pt.zeroize();
    Ok(VaultKey(key))
}

/// Encrypt epoch `new_epoch - 1`'s key under the key of `new_epoch`.
pub fn encrypt_chain_link(
    newer: &VaultKey,
    new_epoch: u32,
    older: &VaultKey,
    vault_id: &str,
) -> Vec<u8> {
    crypto::seal_sym(
        &newer.0,
        new_epoch,
        Purpose::KeyChain,
        &[vault_id.as_bytes()],
        &older.0,
    )
}

pub fn decrypt_chain_link(
    newer: &VaultKey,
    new_epoch: u32,
    link: &[u8],
    vault_id: &str,
) -> Result<VaultKey> {
    if crypto::sym_epoch(link)? != new_epoch {
        return Err(CryptoError::Malformed);
    }
    let mut pt = crypto::open_sym(&newer.0, Purpose::KeyChain, &[vault_id.as_bytes()], link)?;
    let key: Key32 = pt
        .as_slice()
        .try_into()
        .map_err(|_| CryptoError::Malformed)?;
    pt.zeroize();
    Ok(VaultKey(key))
}

/// Key protecting a client's local cache at rest.
pub fn seal_local(key: &Key32, context: &str, plaintext: &[u8]) -> Vec<u8> {
    crypto::seal_sym(
        key,
        0,
        Purpose::LocalCache,
        &[context.as_bytes()],
        plaintext,
    )
}

pub fn open_local(key: &Key32, context: &str, ciphertext: &[u8]) -> Result<Vec<u8>> {
    crypto::open_sym(key, Purpose::LocalCache, &[context.as_bytes()], ciphertext)
}

#[cfg(test)]
mod tests {

    #[test]
    fn app_sign_in_codes() {
        let c = app_sign_in_code("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert_eq!(c.len(), 9);
        assert_eq!(&c[4..5], "-");
        assert!(
            c.chars()
                .all(|ch| ch == '-' || ch.is_ascii_uppercase() || ('2'..='7').contains(&ch))
        );
        // The same for the same challenge, apart for another.
        assert_eq!(
            c,
            app_sign_in_code("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM")
        );
        assert_ne!(
            c,
            app_sign_in_code("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cN")
        );
    }

    use super::*;

    #[test]
    fn versioned_recovery_updates_sign_their_version() {
        let a = AccountSecret::generate();
        let p = a.public();
        let sig = a.sign_recovery_update_v2("u1", 7, b"env");
        assert!(
            p.verify_recovery_update_v2("u1", 7, b"env", None, &sig, None)
                .is_ok()
        );
        assert!(
            p.verify_recovery_update_v2("u1", 8, b"env", None, &sig, None)
                .is_err()
        );
        assert!(
            p.verify_recovery_update_v2("u2", 7, b"env", None, &sig, None)
                .is_err()
        );
        assert!(
            p.verify_recovery_update("u1", b"env", None, &sig, None)
                .is_err(),
            "not the old format"
        );
    }
    #[test]
    fn account_roundtrip_signature_fingerprint() {
        let a = AccountSecret::generate();
        let b = AccountSecret::from_bytes(&a.to_bytes()).unwrap();
        assert_eq!(a.public(), b.public());
        let sig = a.sign_account_key("u1", 1);
        a.public().verify("u1", 1, &sig).unwrap();
        assert!(a.public().verify("u2", 1, &sig).is_err());
        assert!(a.public().verify("u1", 2, &sig).is_err());
        assert_eq!(a.public().fingerprint().len(), 39);
    }

    #[test]
    fn device_wrap() {
        let a = AccountSecret::generate();
        let d = DeviceKey::generate();
        let sealed = wrap_account_for_device(&a, Recipient::X25519(&d.public), "u1", "d1").unwrap();
        let back = d.unwrap_account(&sealed, "u1", "d1").unwrap();
        assert_eq!(back.public(), a.public());
        assert!(d.unwrap_account(&sealed, "u1", "d2").is_err());
        let code = device_verification_code("u1", "d1", &d.public, None, &a.public());
        assert_eq!(code.len(), 14);
        // A substituted account key (or device key) changes the code.
        let other = AccountSecret::generate();
        assert_ne!(
            code,
            device_verification_code("u1", "d1", &d.public, None, &other.public())
        );
        assert_ne!(
            code,
            device_verification_code("u1", "d1", &DeviceKey::generate().public, None, &a.public())
        );
        let sig = a.sign_device_approval("u1", "d1", &d.public);
        a.public()
            .verify_device_approval("u1", "d1", &d.public, None, &sig, None)
            .unwrap();
        assert!(
            a.public()
                .verify_device_approval("u1", "d2", &d.public, None, &sig, None)
                .is_err()
        );
    }

    #[test]
    fn recovery() {
        let a = AccountSecret::generate();
        let rk = RecoveryKey::generate();
        let shown = rk.to_display();
        let parsed = RecoveryKey::parse(&shown.to_lowercase().replace('-', " ")).unwrap();
        assert_eq!(parsed.0, rk.0);
        let env = rk.wrap_account(&a, "u1");
        assert_eq!(
            parsed.unwrap_account(&env, "u1").unwrap().public(),
            a.public()
        );
        assert!(parsed.unwrap_account(&env, "u2").is_err());
        // A single typo is caught by the checksum.
        let mut chars: Vec<char> = shown.chars().collect();
        chars[3] = if chars[3] == 'A' { 'B' } else { 'A' };
        assert!(RecoveryKey::parse(&chars.into_iter().collect::<String>()).is_err());
    }

    #[test]
    fn document_keys() {
        let mut vault = VaultKeyring::new("v");
        vault.insert(1, VaultKey::generate());
        let d1 = VaultKey::generate();
        let env = wrap_doc_key_for_vault(&vault, "n", FIRST_DOC_EPOCH, &d1).unwrap();
        assert_eq!(
            unwrap_doc_key_for_vault(&vault, "n", FIRST_DOC_EPOCH, &env)
                .unwrap()
                .0,
            d1.0
        );
        assert!(unwrap_doc_key_for_vault(&vault, "other", FIRST_DOC_EPOCH, &env).is_err());
        assert!(unwrap_doc_key_for_vault(&vault, "n", FIRST_DOC_EPOCH + 1, &env).is_err());
        // Chains of document keys stop at the first document epoch.
        let d2 = VaultKey::generate();
        let scope = object_scope("v", "n");
        let mut chain = BTreeMap::new();
        chain.insert(
            FIRST_DOC_EPOCH + 1,
            encrypt_chain_link(&d2, FIRST_DOC_EPOCH + 1, &d1, &scope),
        );
        let mut ring = VaultKeyring::new("v");
        ring.insert(FIRST_DOC_EPOCH + 1, d2);
        ring.fill_from_chain_with(&chain, &scope).unwrap();
        assert_eq!(
            ring.epochs().collect::<Vec<_>>(),
            vec![FIRST_DOC_EPOCH, FIRST_DOC_EPOCH + 1]
        );
        let ct = ring.encrypt(Purpose::Update, "n", b"x").unwrap();
        assert!(is_doc_epoch(crypto::sym_epoch(&ct).unwrap()));
        // The vault key cannot read document-key content.
        assert!(vault.decrypt(Purpose::Update, "n", &ct).is_err());
    }

    #[test]
    fn vault_keys_and_chain() {
        let alice = AccountSecret::generate();
        let k1 = VaultKey::generate();
        let sealed = wrap_vault_key(
            &k1,
            "v",
            1,
            "alice",
            Recipient::X25519(&alice.public().enc_public),
        )
        .unwrap();
        let k1b = unwrap_vault_key(&alice, &sealed, "v", 1, "alice").unwrap();
        assert_eq!(k1.0, k1b.0);
        assert!(unwrap_vault_key(&alice, &sealed, "v", 2, "alice").is_err());
        assert!(unwrap_vault_key(&alice, &sealed, "w", 1, "alice").is_err());

        let mut ring1 = VaultKeyring::new("v");
        ring1.insert(1, k1.clone());
        let old_ct = ring1.encrypt(Purpose::Update, "doc", b"old").unwrap();

        // Rotate twice; a newcomer receiving only epoch 3 can read epoch 1 content.
        let k2 = VaultKey::generate();
        let k3 = VaultKey::generate();
        let mut chain = BTreeMap::new();
        chain.insert(2, encrypt_chain_link(&k2, 2, &k1, "v"));
        chain.insert(3, encrypt_chain_link(&k3, 3, &k2, "v"));
        let mut ring = VaultKeyring::new("v");
        ring.insert(3, k3);
        ring.fill_from_chain(&chain).unwrap();
        assert_eq!(ring.epochs().collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_eq!(
            ring.decrypt(Purpose::Update, "doc", &old_ct).unwrap(),
            b"old"
        );
        assert!(ring.decrypt(Purpose::Update, "doc2", &old_ct).is_err());
        let new_ct = ring.encrypt(Purpose::Update, "doc", b"new").unwrap();
        assert_eq!(crypto::sym_epoch(&new_ct).unwrap(), 3);
        // The old keyring cannot read post-rotation content.
        assert_eq!(
            ring1.decrypt(Purpose::Update, "doc", &new_ct),
            Err(CryptoError::MissingEpoch(3))
        );
    }
    #[test]
    fn device_kem_keys() {
        let a = AccountSecret::generate();
        let d = DeviceKey::generate();
        let kem = d.kem_public().unwrap().to_vec();
        assert_eq!(kem.len(), crypto::KEM_PUBLIC_LEN);
        let sealed = wrap_account_for_device(&a, d.recipient(), "u1", "d1").unwrap();
        assert_eq!(crypto::hpke_version(&sealed), Ok(crypto::HPKE_VERSION_KEM));
        assert_eq!(
            d.unwrap_account(&sealed, "u1", "d1").unwrap().public(),
            a.public()
        );
        assert!(d.unwrap_account(&sealed, "u1", "d2").is_err());
        // The stored secrets give the same keys back.
        let seed = d.kem.as_ref().unwrap().seed;
        let back = DeviceKey::from_secrets(d.secret, Some(seed)).unwrap();
        assert_eq!(back.kem_public(), Some(kem.as_slice()));
        assert!(back.unwrap_account(&sealed, "u1", "d1").is_ok());
        // A device without one (made before, not upgraded) can't open it,
        // and is sealed to with X25519.
        let old = DeviceKey::from_secrets(d.secret, None).unwrap();
        assert!(old.kem_public().is_none());
        assert!(old.unwrap_account(&sealed, "u1", "d1").is_err());
        let v1 = wrap_account_for_device(&a, old.recipient(), "u1", "d1").unwrap();
        assert_eq!(crypto::hpke_version(&v1), Ok(crypto::HPKE_VERSION));
        assert!(old.unwrap_account(&v1, "u1", "d1").is_ok());
        assert!(d.unwrap_account(&v1, "u1", "d1").is_ok());

        // The code covers the KEM key: swapping only it changes the code.
        let code = device_verification_code("u1", "d1", &d.public, Some(&kem), &a.public());
        assert_eq!(code.len(), 14);
        assert_ne!(
            code,
            device_verification_code("u1", "d1", &d.public, None, &a.public())
        );
        let swapped = DeviceKem::generate();
        assert_ne!(
            code,
            device_verification_code("u1", "d1", &d.public, Some(&swapped.public), &a.public())
        );
        assert_ne!(
            code,
            device_verification_code(
                "u1",
                "d1",
                &d.public,
                Some(&kem),
                &AccountSecret::generate().public()
            )
        );

        // The approval covers it too.
        let sig = a.sign_device_approval_v2("u1", "d1", &d.public, &kem);
        let p = a.public();
        p.verify_device_approval_v2("u1", "d1", &d.public, &kem, None, &sig, None)
            .unwrap();
        assert!(
            p.verify_device_approval_v2("u1", "d1", &d.public, &swapped.public, None, &sig, None)
                .is_err()
        );
        assert!(
            p.verify_device_approval_v2("u1", "d2", &d.public, &kem, None, &sig, None)
                .is_err()
        );
        assert!(
            p.verify_device_approval("u1", "d1", &d.public, None, &sig, None)
                .is_err(),
            "not the old statement"
        );
    }

    #[test]
    fn account_pq_keys() {
        let a = AccountSecret::generate();
        let pq = a.pq_public();
        assert_eq!(pq.kem_suite, crypto::KEM_SUITE);
        // Derived: the same secret gives the same keys, on any device.
        let again = AccountSecret::from_bytes(&a.to_bytes()).unwrap();
        assert_eq!(again.pq_public(), pq);
        assert_ne!(
            AccountSecret::generate().pq_public().kem_public,
            pq.kem_public
        );

        let signed = a.sign_pq_keys("u1");
        assert_eq!(signed.verify("u1", &a.public()), Ok(&pq));
        assert!(signed.verify("u2", &a.public()).is_err());
        assert!(
            signed
                .verify("u1", &AccountSecret::generate().public())
                .is_err()
        );
        // Every signature counts, each on its own, and none stands in for
        // another.
        type Field = fn(&mut SignedAccountPq) -> &mut Vec<u8>;
        let fields: [Field; 4] = [
            |s| &mut s.ml_dsa_by_ed25519,
            |s| &mut s.ml_dsa_by_ml_dsa,
            |s| &mut s.kem_by_ed25519,
            |s| &mut s.kem_by_ml_dsa,
        ];
        for (i, field) in fields.iter().enumerate() {
            let mut bad = signed.clone();
            field(&mut bad)[10] ^= 1;
            assert!(bad.verify("u1", &a.public()).is_err(), "signature {i}");
            let mut bad = signed.clone();
            field(&mut bad).clear();
            assert!(bad.verify("u1", &a.public()).is_err(), "signature {i}");
        }
        let mut bad = signed.clone();
        bad.kem_by_ml_dsa = bad.ml_dsa_by_ml_dsa.clone();
        assert!(bad.verify("u1", &a.public()).is_err());
        let mut bad = signed.clone();
        bad.ml_dsa_by_ed25519 = bad.kem_by_ed25519.clone();
        assert!(bad.verify("u1", &a.public()).is_err());
        let mut bad = signed.clone();
        bad.keys.kem_public = AccountSecret::generate().pq_public().kem_public;
        assert!(bad.verify("u1", &a.public()).is_err());
        let mut bad = signed.clone();
        bad.keys.kem_suite = 0x0050;
        assert!(bad.verify("u1", &a.public()).is_err());
        // Someone else's keys under one's own Ed25519 signatures: the ML-DSA
        // ones give it away.
        let mallory = AccountSecret::generate();
        let mut theirs = mallory.sign_pq_keys("u1");
        let introduce = ml_dsa_key_statement("u1", &theirs.keys.ml_dsa_public);
        theirs.ml_dsa_by_ed25519 = a.sign(&introduce).to_vec();
        let kem = account_kem_statement("u1", crypto::KEM_SUITE, &theirs.keys.kem_public);
        theirs.kem_by_ed25519 = a.sign(&kem).to_vec();
        assert!(
            theirs.verify("u1", &a.public()).is_ok(),
            "signed by a: a vouches"
        );
        assert_ne!(theirs.keys.pin(), pq.pin());

        // Vault keys sealed to the KEM key open with the account secret.
        let k = VaultKey::generate();
        let sealed = wrap_vault_key(&k, "v", 1, "u1", Recipient::Kem(&pq.kem_public)).unwrap();
        assert_eq!(crypto::hpke_version(&sealed), Ok(crypto::HPKE_VERSION_KEM));
        assert_eq!(unwrap_vault_key(&a, &sealed, "v", 1, "u1").unwrap().0, k.0);
        assert!(unwrap_vault_key(&a, &sealed, "v", 2, "u1").is_err());
        assert!(unwrap_vault_key(&mallory, &sealed, "v", 1, "u1").is_err());
    }

    /// The keys an account secret gives must never change: nothing else
    /// stores them.
    #[test]
    fn derived_key_vectors() {
        let mut bytes = vec![1u8];
        bytes.extend_from_slice(&[0x11; 32]);
        bytes.extend_from_slice(&[0x22; 32]);
        bytes.extend_from_slice(&[0x33; 32]);
        let a = AccountSecret::from_bytes(&bytes).unwrap();
        let hex = |b: &[u8]| data_encoding::HEXLOWER.encode(b);
        assert_eq!(
            hex(&a.kem_seed().0),
            "e04a3d7bea2eae181aaa7eb8661a2b4d9f8712da8dd10e76aabd0f4b971b0d64"
        );
        assert_eq!(
            hex(&a.ml_dsa_seed().0),
            "172b92e4ab37633702e452f801be6eaf9fabd3495da6f322dddb96c57ce9a41a"
        );
        assert_eq!(
            a.pq_public().pin(),
            "7f9a01e4e8d70ac14726aab73e4724f57870093f2bcb0ff1389b39f4fcd5732a"
        );
    }
}
