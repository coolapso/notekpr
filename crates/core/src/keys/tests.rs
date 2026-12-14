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
