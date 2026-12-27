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
