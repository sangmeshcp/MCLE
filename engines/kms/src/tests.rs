use super::*;

fn engine() -> (KmsEngine, SandboxId, Host) {
    let host = mcle_core::build_host(&mcle_core::CoreOptions {
        clock: "fixed:2026-01-01T00:00:00Z".into(),
        ..Default::default()
    })
    .unwrap();
    (KmsEngine::new(&host), SandboxId::default(), host)
}

#[test]
fn symmetric_encryption_names_its_key() {
    let (e, sb, _) = engine();
    e.create(&sb, "k1", KeySpec::Symmetric, None).unwrap();
    let ct = e.encrypt(&sb, "k1", None, b"hello", b"ctx").unwrap();
    let d = e.decrypt(&sb, &ct, b"ctx").unwrap();
    assert_eq!((d.key.as_str(), d.version.as_str()), ("k1", "1"));
    assert_eq!(d.plaintext, b"hello");
    assert_eq!(
        e.decrypt(&sb, &ct, b"other"),
        Err(KmsError::InvalidCiphertext)
    );

    let v2 = e.add_version(&sb, "k1", None, true).unwrap();
    let ct2 = e.encrypt(&sb, "k1", None, b"x", b"").unwrap();
    assert_eq!(e.decrypt(&sb, &ct2, b"").unwrap().version, v2.id);
    // Old ciphertexts still decrypt with their version.
    assert_eq!(e.decrypt(&sb, &ct, b"ctx").unwrap().plaintext, b"hello");

    e.set_enabled(&sb, "k1", "1", false).unwrap();
    assert_eq!(
        e.decrypt(&sb, &ct, b"ctx"),
        Err(KmsError::NotEnabled(VersionState::Disabled))
    );
    assert_eq!(
        e.create(&sb, "k1", KeySpec::Symmetric, None),
        Err(KmsError::KeyExists)
    );
}

#[test]
fn scheduled_destruction() {
    let (e, sb, host) = engine();
    e.create(&sb, "k", KeySpec::Symmetric, None).unwrap();
    let ct = e.encrypt(&sb, "k", None, b"x", b"").unwrap();
    let at = host.clock.now() + time::Duration::days(7);
    let v = e.schedule_destroy(&sb, "k", "1", Some(at)).unwrap();
    assert_eq!(v.state, VersionState::PendingDestruction);
    assert!(e.decrypt(&sb, &ct, b"").is_err());
    assert_eq!(
        e.cancel_destroy(&sb, "k", "1").unwrap().state,
        VersionState::Disabled
    );
    e.set_enabled(&sb, "k", "1", true).unwrap();
    assert!(e.decrypt(&sb, &ct, b"").is_ok());
    e.schedule_destroy(&sb, "k", "1", None).unwrap();
    assert_eq!(
        e.get(&sb, "k").unwrap().versions[0].state,
        VersionState::Destroyed
    );
}

#[test]
fn rsa_encryption_and_signatures() {
    let (e, sb, _) = engine();
    e.create(&sb, "r", KeySpec::Rsa(2048), None).unwrap();
    for p in [
        Padding::Oaep(Hash::Sha1),
        Padding::Oaep(Hash::Sha256),
        Padding::Pkcs1,
    ] {
        let ct = e.rsa_encrypt(&sb, "r", None, p, b"secret").unwrap();
        assert_eq!(ct.len(), 256);
        assert_eq!(e.rsa_decrypt(&sb, "r", None, p, &ct).unwrap(), b"secret");
    }
    // OAEP-SHA256 interoperates with the rsa crate's implementation.
    let pk = e.public_key(&sb, "r", None).unwrap();
    use rsa::pkcs8::DecodePublicKey;
    let public = rsa::PublicKey::from_public_key_der(&pk.der).unwrap();
    let mut rng = crypto_rng();
    let ct = public
        .encrypt(&mut rng, rsa::Oaep::<rsa::sha2::Sha256>::new(), b"interop")
        .unwrap();
    assert_eq!(
        e.rsa_decrypt(&sb, "r", None, Padding::Oaep(Hash::Sha256), &ct)
            .unwrap(),
        b"interop"
    );

    for alg in [
        SignAlg::RsaPkcs1(Hash::Sha256),
        SignAlg::RsaPss(Hash::Sha256),
        SignAlg::RsaPss(Hash::Sha512),
    ] {
        let sig = e.sign(&sb, "r", None, alg, Message::Raw(b"msg")).unwrap();
        let digest = alg.hash().digest(b"msg");
        assert!(e
            .verify(&sb, "r", None, alg, Message::Digest(&digest), &sig)
            .unwrap());
        assert!(!e
            .verify(&sb, "r", None, alg, Message::Raw(b"other"), &sig)
            .unwrap());
    }
    assert_eq!(pk.jwk["kty"], "RSA");
    assert!(pk.pem().starts_with("-----BEGIN PUBLIC KEY-----\nMIIBIjAN"));
}

fn crypto_rng() -> impl rsa::rand_core::TryCryptoRng {
    struct R;
    impl rsa::rand_core::TryRng for R {
        type Error = std::convert::Infallible;
        fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
            Ok(4)
        }
        fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
            Ok(4)
        }
        fn try_fill_bytes(&mut self, d: &mut [u8]) -> Result<(), Self::Error> {
            d.iter_mut().enumerate().for_each(|(i, b)| *b = i as u8 | 1);
            Ok(())
        }
    }
    impl rsa::rand_core::TryCryptoRng for R {}
    R
}

#[test]
fn ec_signatures_and_formats() {
    let (e, sb, _) = engine();
    e.create(&sb, "ec", KeySpec::EcP256, None).unwrap();
    let alg = SignAlg::Ecdsa(Hash::Sha256);
    let digest = Hash::Sha256.digest(b"m");
    let sig = e
        .sign(&sb, "ec", None, alg, Message::Digest(&digest))
        .unwrap();
    assert!(e
        .verify(&sb, "ec", None, alg, Message::Raw(b"m"), &sig)
        .unwrap());
    let fixed = der_to_fixed(&sig, 32).unwrap();
    assert_eq!(fixed.len(), 64);
    assert_eq!(fixed_to_der(&fixed), sig);
    let pk = e.public_key(&sb, "ec", None).unwrap();
    assert_eq!(pk.der.len(), 91);
    assert_eq!(pk.jwk["crv"], "P-256");

    e.create(&sb, "ec384", KeySpec::EcP384, None).unwrap();
    let alg = SignAlg::Ecdsa(Hash::Sha384);
    let sig = e.sign(&sb, "ec384", None, alg, Message::Raw(b"m")).unwrap();
    assert!(e
        .verify(&sb, "ec384", None, alg, Message::Raw(b"m"), &sig)
        .unwrap());
    assert!(matches!(
        e.sign(&sb, "ec384", None, alg, Message::Digest(&[0; 48])),
        Err(KmsError::Unsupported(_))
    ));
}

#[test]
fn hmac_and_import() {
    let (e, sb, _) = engine();
    e.create(&sb, "h", KeySpec::Hmac(256), Some(vec![7u8; 32]))
        .unwrap();
    let mac = e.mac(&sb, "h", None, Hash::Sha256, b"data").unwrap();
    let expect = ring::hmac::sign(
        &ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &[7u8; 32]),
        b"data",
    );
    assert_eq!(mac, expect.as_ref());
    assert!(matches!(
        e.create(&sb, "bad", KeySpec::Symmetric, Some(vec![1; 16])),
        Err(KmsError::InvalidInput(_))
    ));
    assert_eq!(
        e.encrypt(&sb, "h", None, b"x", b""),
        Err(KmsError::WrongKeyType)
    );
}
