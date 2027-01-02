#!/usr/bin/env bash
# Verifies the buildx provenance and SBOM attestation manifests attached to a multi-arch image
# index in the registry (buildx's provenance attestation and the pinned SBOM generator). Every
# release platform must have both an in-toto provenance statement and a non-empty SPDX/CycloneDX
# SBOM statement whose subject digest is that platform's manifest digest.
# Usage: scripts/image-attestations.sh IMAGE DIGEST   (GH_TOKEN with packages:read)
set -euo pipefail

die() {
  echo "image-attestations: $*" >&2
  exit 1
}

(($# == 2)) || die "usage: scripts/image-attestations.sh IMAGE DIGEST"
image=$1
digest=$2
[[ $digest == sha256:* ]] || die "digest must be sha256:…, got $digest"
registry=${image%%/*}
[[ $registry != "$image" ]] || die "image needs a registry host: $image"
repo=${image#*/}
repo=${repo%@*}
api=${REGISTRY_API:-https://$registry}
curl_bin=${CURL:-curl}
platforms=(linux/amd64 linux/386 linux/arm/v7 linux/arm64)

token=${REGISTRY_TOKEN:-}
if [[ -z $token ]]; then
  [[ -n ${GH_TOKEN:-} ]] || die "GH_TOKEN is required to read the registry"
  token=$("$curl_bin" -fsSL -u "${GITHUB_ACTOR:-x-access-token}:$GH_TOKEN" \
    "$api/token?service=$registry&scope=repository:$repo:pull" | jq -er .token) ||
    die "could not get a registry token for $repo"
fi

fetch() {
  local path=$1 accept=$2
  "$curl_bin" -fsSL -H "Authorization: Bearer $token" -H "Accept: $accept" "$api/v2/$repo/$path"
}
accept_index='application/vnd.oci.image.index.v1+json,application/vnd.docker.distribution.manifest.list.v2+json'
accept_manifest='application/vnd.oci.image.manifest.v1+json,application/vnd.docker.distribution.manifest.v2+json'

index=$(fetch "manifests/$digest" "$accept_index") || die "cannot read the image index $image@$digest"
jq -e '.manifests | type == "array" and length > 0' >/dev/null <<<"$index" ||
  die "the image index is malformed"

for platform in "${platforms[@]}"; do
  IFS=/ read -r os arch variant <<<"$platform"
  pd=$(jq -er --arg os "$os" --arg arch "$arch" --arg variant "$variant" '
    [.manifests[] | select(.platform.os == $os and .platform.architecture == $arch
      and ($variant == "" or .platform.variant == $variant)
      and ((.annotations // {})["vnd.docker.reference.type"] // "") != "attestation-manifest")]
    | .[0].digest' <<<"$index") || die "the image index lacks $platform"
  [[ $pd == sha256:* ]] || die "the $platform manifest has no digest"
  pd_hex=${pd#sha256:}
  [[ $pd_hex =~ ^[0-9a-f]{64}$ ]] || die "the $platform manifest digest is malformed: $pd"
  mapfile -t attestations < <(jq -r --arg d "$pd" '
    .manifests[]
    | select(((.annotations // {})["vnd.docker.reference.type"] // "") == "attestation-manifest")
    | select(((.annotations // {})["vnd.docker.reference.digest"] // "") == $d)
    | .digest' <<<"$index")
  ((${#attestations[@]} > 0)) || die "no attestation manifest for $platform ($pd)"
  has_prov=0 has_sbom=0
  for ad in "${attestations[@]}"; do
    [[ $ad == sha256:* ]] || die "an attestation manifest for $platform has no digest"
    manifest=$(fetch "manifests/$ad" "$accept_manifest") || die "cannot read attestation manifest $ad"
    while IFS= read -r layer; do
      [[ -n $layer ]] || continue
      blob=$(fetch "blobs/$layer" '*/*') || die "cannot read attestation blob $layer"
      stype=$(jq -r '._type // empty' <<<"$blob")
      ptype=$(jq -r '.predicateType // empty' <<<"$blob")
      [[ $stype == *in-toto*Statement* ]] || die "attestation $ad isn't an in-toto statement"
      jq -e --arg digest "$pd_hex" '
        .subject | type == "array" and length > 0 and
        any(.[]; (.digest // {}) | to_entries | any(.key == "sha256" and .value == $digest))
      ' >/dev/null <<<"$blob" ||
        die "attestation $ad's subject doesn't match the $platform manifest digest $pd"
      case $ptype in
      *provenance*|*slsa*)
        jq -e '(.predicate | type == "object" and length > 0)
          and ((.predicate.buildDefinition? != null) or (.predicate.builder? != null))' >/dev/null <<<"$blob" ||
          die "the provenance attestation for $platform is empty"
        has_prov=1
        ;;
      *spdx*|*cyclonedx*)
        jq -e '
          (.predicate | type == "object" and length > 0) and
          (if (.predicate.spdxVersion? | type) == "string" then
            (.predicate.spdxVersion | startswith("SPDX-")) and
            (.predicate.packages | type == "array" and length > 0) and
            all(.predicate.packages[];
              (.name | type == "string" and length > 0) and
              (.SPDXID | type == "string" and length > 0)) and
            any(.predicate.packages[];
              (.versionInfo? // "") | type == "string" and length > 0)
          elif (.predicate.bomFormat? | type) == "string" then
            (.predicate.bomFormat == "CycloneDX") and
            (.predicate.components | type == "array" and length > 0) and
            all(.predicate.components[];
              (.name | type == "string" and length > 0)) and
            any(.predicate.components[];
              (.version? // "") | type == "string" and length > 0)
          else false
          end)
        ' >/dev/null <<<"$blob" ||
          die "the SBOM attestation for $platform has no packages or is malformed"
        has_sbom=1
        ;;
      esac
    done < <(jq -r '.layers[]?.digest // empty' <<<"$manifest")
  done
  ((has_prov)) || die "no provenance attestation for $platform"
  ((has_sbom)) || die "no SBOM attestation for $platform"
done

echo "image attestations verified: $image@$digest (${platforms[*]})"
