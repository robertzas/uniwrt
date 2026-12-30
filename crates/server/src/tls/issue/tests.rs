//! Certificates checked as a client checks them: webpki, with the CA as the only root.

use std::{sync::Arc, time::Duration};

use rustls::{
    RootCertStore,
    client::{WebPkiServerVerifier, danger::ServerCertVerifier as _},
    crypto::ring,
    pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject as _},
};
use uniwrt_core::Timestamp;

use super::{Ca, LEAF_LIFETIME, RENEW_BEFORE};
use crate::tls::names::{Host, Names, Permitted, TlsName};

/// 2026-10-30T00:00:00Z.
const NOW: Timestamp = Timestamp::from_unix_secs(1_793_318_400);

fn names(configured: &[&str]) -> Names {
    let configured: Vec<TlsName> = configured.iter().map(|n| n.parse().unwrap()).collect();
    let host = Host {
        hostname: Some("homeserver".into()),
        addresses: vec!["192.168.1.10".parse().unwrap()],
    };
    Names::wanted(&configured, &[], &host)
}

/// Verifies the leaf for `name` at `at`, as a client that trusts only the CA.
fn verify(ca: &Ca, leaf: &super::Leaf, name: &str, at: Timestamp) -> Result<(), rustls::Error> {
    #[expect(
        deprecated,
        reason = "ring has no post-quantum key exchange; kept for the cross builds (D-168)"
    )]
    let provider = Arc::new(ring::default_provider());
    let mut roots = RootCertStore::empty();
    roots.add(ca.der().unwrap()).unwrap();
    let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
        .build()
        .unwrap();
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(leaf.cert.as_bytes())
        .collect::<Result<_, _>>()
        .unwrap();
    let at = UnixTime::since_unix_epoch(Duration::from_millis(at.as_unix_ms().try_into().unwrap()));
    verifier
        .verify_server_cert(
            &chain[0],
            &[],
            &ServerName::try_from(name).unwrap(),
            &[],
            at,
        )
        .map(|_| ())
}

#[test]
fn the_leaf_verifies_for_each_of_its_names() {
    let wanted = names(&["uniwrt.example.com", "203.0.113.9"]);
    let ca = Ca::create(Permitted::for_ca(&wanted), NOW).unwrap();
    assert!(ca.name.starts_with("uniwrt local CA "), "{}", ca.name);
    let leaf = ca.issue(&wanted, NOW).unwrap();
    for name in [
        "localhost",
        "uniwrt.lan",
        "homeserver",
        "homeserver.lan",
        "uniwrt.example.com",
        "127.0.0.1",
        "::1",
        "192.168.1.10",
        "203.0.113.9",
    ] {
        verify(&ca, &leaf, name, NOW).unwrap_or_else(|err| panic!("{name}: {err}"));
    }
    for name in ["other.lan", "192.168.1.11"] {
        assert!(verify(&ca, &leaf, name, NOW).is_err(), "{name}");
    }
}

/// ECDSA P-256 for both (D-039), whatever rcgen's default (P-384 since 0.14.11).
#[test]
fn the_ca_and_the_leaf_have_p256_keys() {
    let wanted = names(&[]);
    let ca = Ca::create(Permitted::for_ca(&wanted), NOW).unwrap();
    let leaf = ca.issue(&wanted, NOW).unwrap();
    for pem in [&ca.key, &leaf.key] {
        let key = rcgen::KeyPair::from_pem(pem).unwrap();
        assert!(key.is_compatible(&rcgen::PKCS_ECDSA_P256_SHA256));
    }
}

#[test]
fn the_constraints_stop_the_ca_from_signing_other_names() {
    let ca = Ca::create(Permitted::local(), NOW).unwrap();
    let mut names = Names::default();
    names.dns.insert("www.example.com".into());
    let leaf = ca.issue(&names, NOW).unwrap();
    let err = verify(&ca, &leaf, "www.example.com", NOW).unwrap_err();
    assert!(err.to_string().contains("NameConstraint"), "{err}");

    let mut names = Names::default();
    names.ips.insert("8.8.8.8".parse().unwrap());
    let leaf = ca.issue(&names, NOW).unwrap();
    assert!(verify(&ca, &leaf, "8.8.8.8", NOW).is_err());
}

#[test]
fn validity_starts_a_day_early_and_lasts_397_days() {
    let wanted = names(&[]);
    let ca = Ca::create(Permitted::for_ca(&wanted), NOW).unwrap();
    let leaf = ca.issue(&wanted, NOW).unwrap();
    assert_eq!(leaf.not_after, NOW.saturating_add(LEAF_LIFETIME));
    let hour = Duration::from_hours(1);
    verify(&ca, &leaf, "uniwrt.lan", NOW.saturating_sub(23 * hour)).unwrap();
    assert!(verify(&ca, &leaf, "uniwrt.lan", NOW.saturating_sub(25 * hour)).is_err());
    verify(
        &ca,
        &leaf,
        "uniwrt.lan",
        leaf.not_after.saturating_sub(hour),
    )
    .unwrap();
    assert!(
        verify(
            &ca,
            &leaf,
            "uniwrt.lan",
            leaf.not_after.saturating_add(hour)
        )
        .is_err()
    );
}

#[test]
fn a_leaf_is_renewed_when_it_nears_expiry_its_names_change_or_its_ca_does() {
    let wanted = names(&[]);
    let ca = Ca::create(Permitted::for_ca(&wanted), NOW).unwrap();
    let leaf = ca.issue(&wanted, NOW).unwrap();
    assert_eq!(leaf.renewal(&ca.name, &wanted, NOW), None);
    assert_eq!(
        leaf.renewal(
            &ca.name,
            &wanted,
            NOW.saturating_sub(Duration::from_hours(48))
        ),
        Some("its validity is in the future")
    );

    let late = leaf.not_after.saturating_sub(RENEW_BEFORE);
    assert_eq!(leaf.renewal(&ca.name, &wanted, late), None);
    let later = late.saturating_add(Duration::from_secs(1));
    assert_eq!(
        leaf.renewal(&ca.name, &wanted, later),
        Some("it expires soon")
    );

    assert_eq!(
        leaf.renewal(&ca.name, &names(&["10.9.9.9"]), NOW),
        Some("the names changed")
    );
    let other = Ca::create(Permitted::for_ca(&wanted), NOW).unwrap();
    assert_eq!(
        leaf.renewal(&other.name, &wanted, NOW),
        Some("its CA changed")
    );
}

#[test]
fn the_stored_forms_round_trip_and_serve() {
    let wanted = names(&[]);
    let ca = Ca::create(Permitted::for_ca(&wanted), NOW).unwrap();
    let leaf = ca.issue(&wanted, NOW).unwrap();
    let ca_json = serde_json::to_vec(&ca).unwrap();
    let ca: Ca = serde_json::from_slice(&ca_json).unwrap();
    let leaf: super::Leaf = serde_json::from_slice(&serde_json::to_vec(&leaf).unwrap()).unwrap();
    assert_eq!(leaf.renewal(&ca.name, &wanted, NOW), None);
    #[expect(
        deprecated,
        reason = "ring has no post-quantum key exchange; kept for the cross builds (D-168)"
    )]
    let provider = ring::default_provider();
    let key = leaf.certified_key(ca.der().unwrap(), &provider).unwrap();
    assert_eq!(key.cert.len(), 2);
    assert_eq!(key.cert[1], ca.der().unwrap());
}

#[test]
fn a_ca_is_replaced_when_it_is_not_valid_or_lacks_remaining_lifetime() {
    use super::CA_RENEW_BEFORE;

    let wanted = names(&[]);
    let ca = Ca::create(Permitted::for_ca(&wanted), NOW).unwrap();
    assert_eq!(
        ca.not_before,
        Some(NOW.saturating_sub(Duration::from_hours(24)))
    );
    assert_eq!(ca.replacement(NOW), None);
    // A clock behind the CA's not_before keeps it: a new CA at the wrong time would be expired
    // once the clock steps; expired, or within a year of expiry, still replaces it.
    assert_eq!(
        ca.replacement(NOW.saturating_sub(Duration::from_hours(48))),
        None
    );
    assert_eq!(
        ca.replacement(ca.not_after.saturating_add(Duration::from_secs(1))),
        Some("it has expired")
    );
    assert_eq!(
        ca.replacement(
            ca.not_after
                .saturating_sub(CA_RENEW_BEFORE)
                .saturating_add(Duration::from_secs(1))
        ),
        Some("it expires soon")
    );
    let mut empty = Ca::create(Permitted::for_ca(&wanted), NOW).unwrap();
    empty.not_before = Some(empty.not_after);
    assert_eq!(empty.replacement(NOW), Some("its validity is empty"));
}

#[test]
fn signing_refuses_an_expired_or_empty_ca() {
    let wanted = names(&[]);
    let mut ca = Ca::create(Permitted::for_ca(&wanted), NOW).unwrap();
    let expired = ca.not_after.saturating_add(Duration::from_hours(48));
    let Err(err) = ca.issue(&wanted, expired) else {
        panic!("an expired CA must not sign");
    };
    assert!(err.to_string().contains("validity window"), "{err:#}");
    ca.not_before = Some(ca.not_after);
    let Err(err) = ca.issue(&wanted, NOW) else {
        panic!("an empty CA must not sign");
    };
    assert!(err.to_string().contains("validity window"), "{err:#}");
}

#[test]
fn an_old_ca_without_not_before_still_deserializes_and_is_valid() {
    let wanted = names(&[]);
    let ca = Ca::create(Permitted::for_ca(&wanted), NOW).unwrap();
    let mut json = serde_json::to_value(&ca).unwrap();
    json.as_object_mut().unwrap().remove("not_before");
    let old: Ca = serde_json::from_value(json).unwrap();
    assert_eq!(old.not_before, None);
    assert_eq!(old.replacement(NOW), None);
    // An epoch-0 CA from before NTP is long expired by 2026.
    let epoch_ca = Ca::create(Permitted::for_ca(&wanted), Timestamp::from_unix_ms(0)).unwrap();
    assert_eq!(epoch_ca.replacement(NOW), Some("it has expired"));
}
