//! Raw secrets (D-073) and the trial render: the node rendered with every package render writes
//! managed, using the secrets found so far and stand-ins for the controller's 802.11r keys.

use std::collections::BTreeMap;

use uniwrt_model::site::{
    SecretRef, SiteConfig,
    node::{RawSection, RawValue},
};
use uniwrt_render::{Issue, RENDERABLE, Rendered, Secrets, Target};

use crate::{Source, node_config};

/// Seals the raw options that hold secrets (D-073): the site keeps them as references. A
/// secret-named list can't be sealed as one reference without losing its list shape, so the
/// node is refused instead of keeping the values in plain text.
pub(super) fn seal(
    raws: &mut [RawSection],
    secrets: &mut BTreeMap<SecretRef, String>,
    mint: &mut dyn FnMut() -> SecretRef,
) -> Result<(), Issue> {
    for (index, raw) in raws.iter().enumerate() {
        for (name, value) in &raw.options {
            if uniwrt_model::site::node::is_secret_option(name)
                && matches!(value, RawValue::List(_))
            {
                return Err(Issue::new(
                    format!("node/raw/{index}/options/{name}"),
                    format!(
                        "A secret option can't be a list: {}'s {name} holds secrets",
                        raw.package
                    ),
                ));
            }
        }
    }
    for (name, value) in raws.iter_mut().flat_map(|raw| raw.options.iter_mut()) {
        if let RawValue::Option(text) = value
            && uniwrt_model::site::node::is_secret_option(name)
        {
            let secret = mint();
            secrets.insert(secret.clone(), std::mem::take(text));
            *value = RawValue::Secret { secret };
        }
    }
    Ok(())
}

/// The trial's secrets: the values found, and a stand-in for the controller's 802.11r keys,
/// which aren't the import's to read.
pub(crate) struct Trial<'a>(pub(crate) &'a BTreeMap<SecretRef, String>);

impl Secrets for Trial<'_> {
    fn get(&self, secret: &SecretRef) -> Option<&str> {
        self.0.get(secret).map(String::as_str)
    }

    fn ft_key(&self, _wlan: &str) -> Option<&str> {
        Some("0000000000000000000000000000000000000000000000000000000000000000")
    }
}

/// Renders the node with every package render writes managed.
pub(super) fn trial(
    site: &SiteConfig,
    secrets: &BTreeMap<SecretRef, String>,
    source: &Source<'_>,
) -> Result<Rendered, Vec<uniwrt_render::Issue>> {
    let mut trial = site.clone();
    node_config(&mut trial, source.node).managed = RENDERABLE.into_iter().collect();
    uniwrt_render::render(
        &trial,
        &Trial(secrets),
        Target {
            node: source.node,
            role: source.role,
            facts: source.facts,
            current: source.packages,
            controller: uniwrt_render::held_controller(source.packages),
            backhaul: &[],
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRETS: [&str; 9] = [
        "community",
        "pre_shared_key",
        "shared_key",
        "privkey",
        "auth_key",
        "authkey",
        "wpa_psk",
        "psk_key",
        "passwd",
    ];

    #[test]
    fn secret_names_are_sealed_and_plain_options_stay_visible() {
        let mut raw = RawSection::new("snmpd", "snmpd", None);
        for (name, value) in SECRETS
            .into_iter()
            .map(|name| (name, "secret-value"))
            .chain([("ssid", "home"), ("public_key", "public")])
        {
            raw.options
                .insert(name.to_owned(), RawValue::Option(value.to_owned()));
        }
        let mut raws = vec![raw];
        let mut secrets = BTreeMap::new();
        let mut next = 1_u128;
        seal(&mut raws, &mut secrets, &mut || {
            let secret = SecretRef::numbered(next);
            next += 1;
            secret
        })
        .unwrap();
        assert_eq!(secrets.len(), SECRETS.len());
        for name in SECRETS {
            assert!(
                matches!(raws[0].options[name], RawValue::Secret { .. }),
                "{name}"
            );
        }
        for name in ["ssid", "public_key"] {
            assert!(
                matches!(raws[0].options[name], RawValue::Option(_)),
                "{name}"
            );
        }
        assert!(secrets.values().all(|value| value == "secret-value"));
    }

    #[test]
    fn a_secret_list_is_refused_instead_of_leaking_in_plaintext() {
        let mut raw = RawSection::new("wireless", "wifi-iface", None);
        raw.options.insert(
            "pre_shared_key".to_owned(),
            RawValue::List(vec!["a".to_owned(), "b".to_owned()]),
        );
        let mut secrets = BTreeMap::new();
        let issue = seal(&mut [raw], &mut secrets, &mut || SecretRef::numbered(1)).unwrap_err();
        assert_eq!(issue.path, "node/raw/0/options/pre_shared_key");
        assert!(issue.message.contains("pre_shared_key"), "{issue:?}");
        assert!(secrets.is_empty());
    }
}
