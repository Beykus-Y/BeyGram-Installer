use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use serde_json::{Value, json};

use super::*;

const ORIGIN: &str = "https://packages.example.invalid";
const BODY: &[u8] = b"synthetic file bytes";
const NOW: u64 = 20;
const IOS: [u32; 3] = [17, 0, 0];

fn key() -> Ed25519KeyPair {
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap()
}

fn verifier(channel: Channel, key: &Ed25519KeyPair) -> Verifier {
    Verifier::new(
        channel,
        key.public_key().as_ref().try_into().unwrap(),
        ORIGIN,
    )
    .unwrap()
}

fn manifest() -> Value {
    json!({
        "schema": 1,
        "channel": "release",
        "version": "0.4.0",
        "build": 20,
        "url": format!("{ORIGIN}/fixture.bin"),
        "size": BODY.len(),
        "sha256": hex::encode(digest::digest(&digest::SHA256, BODY)),
        "published_at": 10,
        "expires_at": 30,
        "minimum_ios": IOS
    })
}

fn sign(key: &Ed25519KeyPair, bytes: &[u8]) -> signature::Signature {
    key.sign(&[SIGNATURE_CONTEXT, bytes].concat())
}

fn check(
    verifier: &Verifier,
    signing_key: &Ed25519KeyPair,
    json: &Value,
    now: u64,
    ios: [u32; 3],
    floor: Option<UpdateFloor>,
) -> Result<VerifiedManifest, Error> {
    let data = serde_json::to_vec(json).unwrap();
    let signature = sign(signing_key, &data);
    verifier.verify(&data, signature.as_ref(), now, ios, floor)
}

#[test]
fn signed_same_channel_manifest_verifies_exact_bytes() {
    let key = key();
    let verifier = verifier(Channel::Release, &key);
    let meta = check(&verifier, &key, &manifest(), NOW, IOS, None).unwrap();
    assert_eq!(meta.channel(), Channel::Release);
    assert_eq!(meta.version(), "0.4.0.0".parse().unwrap());
    assert_eq!(meta.build(), 20);
    assert_eq!(meta.size(), BODY.len() as u64);
    assert_eq!(meta.url().as_str(), format!("{ORIGIN}/fixture.bin"));
    meta.verify_package(BODY).unwrap();

    let mut changed = BODY.to_vec();
    changed[0] ^= 1;
    assert!(matches!(
        meta.verify_package(&changed[..]),
        Err(Error::PackageDigest)
    ));
    assert!(matches!(
        meta.verify_package(&BODY[..BODY.len() - 1]),
        Err(Error::PackageSize)
    ));
    assert!(matches!(
        meta.verify_package(BODY.chain(&b"+"[..])),
        Err(Error::PackageSize)
    ));
}

#[test]
fn channels_use_independent_keys_and_signed_markers() {
    let release_key = key();
    let dev_key = key();
    let release = verifier(Channel::Release, &release_key);
    let dev = verifier(Channel::Dev, &dev_key);

    assert!(matches!(
        check(&release, &dev_key, &manifest(), NOW, IOS, None),
        Err(Error::Signature)
    ));
    assert!(matches!(
        check(&dev, &dev_key, &manifest(), NOW, IOS, None),
        Err(Error::WrongChannel)
    ));
    let mut dev_manifest = manifest();
    dev_manifest["channel"] = json!("dev");
    let ready = check(&dev, &dev_key, &dev_manifest, NOW, IOS, None).unwrap();
    assert_eq!(ready.channel(), Channel::Dev);
    assert!(matches!(
        check(&release, &release_key, &dev_manifest, NOW, IOS, None),
        Err(Error::WrongChannel)
    ));
}

#[test]
fn rejects_mutation_wrong_context_and_oversized_manifest_before_parsing() {
    let key = key();
    let verifier = verifier(Channel::Release, &key);
    let mut data = serde_json::to_vec(&manifest()).unwrap();
    let signature = sign(&key, &data);
    data.push(b' ');
    assert!(matches!(
        verifier.verify(&data, signature.as_ref(), NOW, IOS, None),
        Err(Error::Signature)
    ));
    let without_context = key.sign(&data);
    assert!(matches!(
        verifier.verify(&data, without_context.as_ref(), NOW, IOS, None),
        Err(Error::Signature)
    ));
    assert!(matches!(
        verifier.verify(&vec![0; MAX_METADATA_BYTES + 1], &[], NOW, IOS, None),
        Err(Error::MetadataTooLarge)
    ));
}

#[test]
fn fails_closed_on_unsupported_schema_and_malformed_fields() {
    let key = key();
    let verifier = verifier(Channel::Release, &key);
    for (field, invalid) in [
        ("extra", json!(1)),
        ("build", json!(0)),
        ("version", json!("0.04.0")),
        ("version", json!("0.4.0-preview")),
        ("version", json!("0.4.0.0.1")),
        ("size", json!(0)),
        ("size", json!(MAX_PACKAGE_BYTES + 1)),
        ("sha256", json!("not a SHA-256 digest")),
        ("minimum_ios", json!([17, 0])),
        ("expires_at", json!(10)),
        ("expires_at", json!(10 + MAX_LIFETIME_SECONDS + 1)),
    ] {
        let mut sample = manifest();
        sample[field] = invalid;
        assert!(
            matches!(
                check(&verifier, &key, &sample, NOW, IOS, None),
                Err(Error::Metadata)
            ),
            "unexpected result for {field}"
        );
    }
    let unknown = json!({"schema": 2, "future": true});
    assert!(matches!(
        check(&verifier, &key, &unknown, NOW, IOS, None),
        Err(Error::UnsupportedSchema)
    ));
    let mut duplicate = serde_json::to_vec(&manifest()).unwrap();
    assert_eq!(duplicate.pop(), Some(b'}'));
    duplicate.extend_from_slice(br#","build":200}"#);
    let sig = sign(&key, &duplicate);
    assert!(matches!(
        verifier.verify(&duplicate, sig.as_ref(), NOW, IOS, None),
        Err(Error::Metadata)
    ));
}

#[test]
fn enforces_https_and_the_exact_trusted_origin() {
    let key = key();
    let verifier = verifier(Channel::Release, &key);
    for url in [
        "http://packages.example.invalid/fixture.bin",
        "https://example.invalid/fixture.bin",
        "https://packages.example.invalid:444/fixture.bin",
        "https://user@packages.example.invalid/fixture.bin",
        "https://@packages.example.invalid/fixture.bin",
        "https:///packages.example.invalid/fixture.bin",
        "https://packages.example.invalid/fixture.bin#fragment",
    ] {
        let mut sample = manifest();
        sample["url"] = json!(url);
        assert!(matches!(
            check(&verifier, &key, &sample, NOW, IOS, None),
            Err(Error::Origin)
        ));
    }
}

#[test]
fn differentiates_stale_unsupported_os_and_version_floor() {
    let key = key();
    let verifier = verifier(Channel::Release, &key);
    let data = manifest();
    for now in [9, 30, 31] {
        assert!(matches!(
            check(&verifier, &key, &data, now, IOS, None),
            Err(Error::Stale)
        ));
    }
    check(&verifier, &key, &data, 10, IOS, None).unwrap();
    assert!(matches!(
        check(&verifier, &key, &data, NOW, [16, 9, 9], None),
        Err(Error::UnsupportedOs)
    ));

    let floor = |version: &str, build| {
        Some(UpdateFloor {
            version: version.parse().unwrap(),
            build,
        })
    };
    assert!(matches!(
        check(&verifier, &key, &data, NOW, IOS, floor("0.4.0", 21)),
        Err(Error::Downgrade)
    ));
    assert!(matches!(
        check(&verifier, &key, &data, NOW, IOS, floor("0.4.1", 19)),
        Err(Error::Downgrade)
    ));
    assert!(matches!(
        check(&verifier, &key, &data, NOW, IOS, floor("0.4.0", 20)),
        Err(Error::NotNewer)
    ));
    check(&verifier, &key, &data, NOW, IOS, floor("0.4.0", 19)).unwrap();
}
