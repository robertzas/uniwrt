//! Fitting one node to the import (D-072): its sections renamed as render names them, paired
//! with the rendered ones, and what the model doesn't hold kept raw, so that the import renders
//! as the node is, up to the residual: the options render writes its own way.
//!
//! The stages live in their own modules: [`pairing`] matches a node's sections with render's,
//! [`merge`] keeps what the model doesn't hold (whole sections, kept options merged onto a
//! paired one), [`rename`] gives interfaces, zones and WLANs render's names, [`residual`]
//! computes what an apply would still change and what options mean the same, and [`seal`]
//! turns raw secrets into vault references and runs the trial render.

use std::collections::BTreeMap;

use uniwrt_model::{
    node::NodeRole,
    site::{SecretRef, SiteConfig, node::ManagedPackage},
};
use uniwrt_render::RENDERABLE;
use uniwrt_uci::Package;

use crate::{NodeImport, Source, node_config, read::Renames};

mod classify;
mod merge;
mod pairing;
mod rename;
mod residual;
mod seal;

#[cfg(test)]
pub(crate) use residual::consumed;
#[cfg(test)]
pub(crate) use seal::Trial;

/// The secrets found so far, and how to name a new one.
pub(crate) type Vault<'a> = (
    &'a mut BTreeMap<SecretRef, String>,
    &'a mut dyn FnMut() -> SecretRef,
);

pub(crate) fn node(
    site: &mut SiteConfig,
    vault: Vault<'_>,
    source: &Source<'_>,
    renames: &Renames,
) -> NodeImport {
    let (secrets, mint) = vault;
    let mut original: BTreeMap<_, Package> = RENDERABLE
        .iter()
        .map(|&p| {
            let package = source
                .packages
                .get(p.name())
                .cloned()
                .unwrap_or_else(|| Package::new(p.name()));
            (p, package)
        })
        .collect();
    let names: BTreeMap<_, Vec<Option<String>>> = original
        .iter()
        .map(|(p, package)| {
            (
                *p,
                package.sections.iter().map(|s| s.name.clone()).collect(),
            )
        })
        .collect();
    rename::interfaces(&mut original, &renames.interfaces);
    if let Some(wireless) = original.get_mut(&ManagedPackage::Wireless) {
        // The controller's 802.11r keys replace the node's own (D-085): they never go raw.
        for iface in wireless
            .sections
            .iter_mut()
            .filter(|s| s.kind == "wifi-iface")
        {
            iface.remove("r0kh");
            iface.remove("r1kh");
        }
    }
    rename::queues(&mut original, &renames.queues);
    if source.role == NodeRole::Gateway
        && let Some(firewall) = original.get_mut(&ManagedPackage::Firewall)
    {
        rename::zones(firewall, &renames.zones);
    }
    node_config(site, source.node).raw.clear();
    let failed = |issues| NodeImport {
        node: source.node,
        role: source.role,
        sections: Vec::new(),
        residual: Vec::new(),
        issues,
        warnings: Vec::new(),
        confidence: 0,
    };
    let rendered = match seal::trial(site, secrets, source) {
        Ok(rendered) => rendered,
        Err(issues) => return failed(issues),
    };
    rename::wifi(&mut original, &rendered);
    // An access point's firewall is off (D-067) unless it carries a line, which turns it on.
    let ap_firewall = source.role != NodeRole::Gateway
        && !site.wan.lines.iter().any(|line| line.node == source.node);
    let (sections, mut raws, confidence) = classify::classify(
        &mut original,
        &names,
        &rendered,
        renames,
        source,
        ap_firewall,
    );
    if let Err(issue) = seal::seal(&mut raws, secrets, mint) {
        return failed(vec![issue]);
    }
    node_config(site, source.node).raw = raws;
    let rendered = match seal::trial(site, secrets, source) {
        Ok(rendered) => rendered,
        Err(issues) => return failed(issues),
    };
    let residual = residual::residual(&original, &rendered);
    NodeImport {
        node: source.node,
        role: source.role,
        sections,
        residual,
        issues: Vec::new(),
        warnings: rendered.warnings,
        confidence,
    }
}
