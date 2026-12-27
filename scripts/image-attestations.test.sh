#!/usr/bin/env bash
# Tests scripts/image-attestations.sh against a stubbed registry: valid provenance/SBOM
# attestations for all four platforms pass; missing attestations, empty predicates, empty SBOM
# packages and subject digests that differ from the platform manifest are refused.
set -euo pipefail
cd "$(dirname "$0")/.."

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
zero() { printf '%064d' 0; }
hex() { printf '%s' "$1" | sha256sum | cut -d' ' -f1; }

make_index() {
  local omit=${1:-} first=1 key os arch variant plat kind d
  printf '{"schemaVersion":2,"mediaType":"application/vnd.oci.image.index.v1+json","manifests":['
  while read -r key os arch variant; do
    d=$(hex "$key")
    if [[ $variant == - ]]; then
      plat='"os":"'$os'","architecture":"'$arch'"'
    else
      plat='"os":"'$os'","architecture":"'$arch'","variant":"'$variant'"'
    fi
    for kind in platform attestation; do
      if [[ $kind == attestation && $key == "${omit:-}" ]]; then continue; fi
      ((first)) || printf ','
      first=0
      if [[ $kind == platform ]]; then
        printf '{"mediaType":"application/vnd.oci.image.manifest.v1+json","digest":"sha256:%s","size":1,"platform":{%s}}' \
          "$d" "$plat"
      else
        printf '{"mediaType":"application/vnd.oci.image.manifest.v1+json","digest":"sha256:att-%s","size":1,"platform":{"os":"unknown","architecture":"unknown"},"annotations":{"vnd.docker.reference.type":"attestation-manifest","vnd.docker.reference.digest":"sha256:%s"}}' \
          "$key" "$d"
      fi
    done
  done <<'EOF'
amd64 linux amd64 -
386 linux 386 -
arm linux arm v7
arm64 linux arm64 -
EOF
  printf ']}\n'
}

write_prov() {
  local key=$1 digest=${2:-$(hex "$1")}
  cat >"$tmp/blob-prov-$key.json" <<EOF
{"_type":"https://in-toto.io/Statement/v1","predicateType":"https://slsa.dev/provenance/v1","subject":[{"name":"ghcr.io/uniwrt/uniwrt@sha256:$digest","digest":{"sha256":"$digest"}}],"predicate":{"buildDefinition":{"buildType":"https://mobyproject.org/buildkit@v1"}}}
EOF
}

write_sbom() {
  local key=$1 digest=${2:-$(hex "$1")} packages=${3:-}
  if [[ -z $packages ]]; then
    packages='[{"name":"uniwrt","versionInfo":"0.99.0","SPDXID":"SPDXRef-Package-uniwrt"},{"name":"ring","versionInfo":"0.17.14","SPDXID":"SPDXRef-Package-ring"},{"name":"rustls","versionInfo":"0.23.48","SPDXID":"SPDXRef-Package-rustls"}]'
  fi
  cat >"$tmp/blob-sbom-$key.json" <<EOF
{"_type":"https://in-toto.io/Statement/v1","predicateType":"https://spdx.dev/Document","subject":[{"name":"ghcr.io/uniwrt/uniwrt@sha256:$digest","digest":{"sha256":"$digest"}}],"predicate":{"spdxVersion":"SPDX-2.3","SPDXID":"SPDXRef-DOCUMENT","name":"uniwrt","packages":$packages}}
EOF
}

reset_fixtures() {
  local key
  for key in amd64 386 arm arm64; do
    cat >"$tmp/manifest-$key.json" <<EOF
{"schemaVersion":2,"layers":[{"digest":"sha256:prov-$key"},{"digest":"sha256:sbom-$key"}]}
EOF
    write_prov "$key"
    write_sbom "$key"
  done
}

cat >"$tmp/curl" <<'EOF'
#!/usr/bin/env bash
url=${!#}
printf '%s\n' "$url" >>"$CALLS"
case $url in
*/token\?*) printf '{"token":"test-token"}\n' ;;
*/manifests/sha256:index) cat "$FIXTURES/index.json" ;;
*/manifests/sha256:att-*)
  key=${url##*sha256:att-}
  cat "$FIXTURES/manifest-$key.json"
  ;;
*/blobs/sha256:prov-*)
  key=${url##*sha256:prov-}
  cat "$FIXTURES/blob-prov-$key.json"
  ;;
*/blobs/sha256:sbom-*)
  key=${url##*sha256:sbom-}
  cat "$FIXTURES/blob-sbom-$key.json"
  ;;
*) exit 22 ;;
esac
EOF
chmod +x "$tmp/curl"
run() {
  FIXTURES=$tmp CALLS=$tmp/calls CURL=$tmp/curl REGISTRY_API=https://registry.invalid \
    GH_TOKEN=test GITHUB_ACTOR=actor scripts/image-attestations.sh ghcr.io/uniwrt/uniwrt sha256:index
}

reset_fixtures
make_index >"$tmp/index.json"
out=$(run) || fail "valid attestations failed: $out"
[[ $out == *"image attestations verified"* ]] || fail "valid output: $out"
grep -q '/token?service=ghcr.io&scope=repository:uniwrt/uniwrt:pull' "$tmp/calls" ||
  fail "no registry token request"

# A platform without an attestation manifest is refused.
make_index arm64 >"$tmp/index.json"
if out=$(run 2>&1); then fail "a missing attestation passed: $out"; fi
[[ $out == *"no attestation manifest for linux/arm64"* ]] || fail "missing attestation error: $out"

# An attestation manifest with only provenance (no SBOM) is refused.
reset_fixtures
make_index >"$tmp/index.json"
cat >"$tmp/manifest-arm64.json" <<'EOF'
{"schemaVersion":2,"layers":[{"digest":"sha256:prov-arm64"}]}
EOF
if out=$(run 2>&1); then fail "a missing SBOM attestation passed: $out"; fi
[[ $out == *"no SBOM attestation for linux/arm64"* ]] || fail "missing SBOM error: $out"

# An empty provenance predicate is refused.
reset_fixtures
cat >"$tmp/blob-prov-amd64.json" <<EOF
{"_type":"https://in-toto.io/Statement/v1","predicateType":"https://slsa.dev/provenance/v1","subject":[{"name":"uniwrt","digest":{"sha256":"$(hex amd64)"}}],"predicate":{}}
EOF
if out=$(run 2>&1); then fail "an empty provenance passed: $out"; fi
[[ $out == *"provenance attestation for linux/amd64 is empty"* ]] || fail "empty provenance error: $out"

# A subject digest that is not the platform manifest's digest is refused.
reset_fixtures
write_prov amd64 "$(zero)"
if out=$(run 2>&1); then fail "a wrong provenance subject digest passed: $out"; fi
[[ $out == *"attestation sha256:att-amd64's subject doesn't match the linux/amd64 manifest digest"* ]] ||
  fail "wrong provenance subject digest error: $out"

# The SBOM statement's subject digest must match too.
reset_fixtures
write_sbom amd64 "$(zero)"
if out=$(run 2>&1); then fail "a wrong SBOM subject digest passed: $out"; fi
[[ $out == *"attestation sha256:att-amd64's subject doesn't match the linux/amd64 manifest digest"* ]] ||
  fail "wrong SBOM subject digest error: $out"

# An SBOM with no packages is refused.
reset_fixtures
write_sbom amd64 "$(hex amd64)" '[]'
if out=$(run 2>&1); then fail "an empty SBOM package list passed: $out"; fi
[[ $out == *"SBOM attestation for linux/amd64 has no packages"* ]] || fail "empty SBOM packages error: $out"

# A package entry without a name or version is not meaningful content.
reset_fixtures
write_sbom amd64 "$(hex amd64)" '[{"name":"","versionInfo":"1.0.0","SPDXID":"SPDXRef-Package-x"}]'
if out=$(run 2>&1); then fail "an unnamed SBOM package passed: $out"; fi
[[ $out == *"SBOM attestation for linux/amd64 has no packages"* ]] || fail "unnamed SBOM package error: $out"
reset_fixtures
write_sbom amd64 "$(hex amd64)" '[{"name":"uniwrt","SPDXID":"SPDXRef-Package-uniwrt"}]'
if out=$(run 2>&1); then fail "an unversioned SBOM package passed: $out"; fi
[[ $out == *"SBOM attestation for linux/amd64 has no packages"* ]] || fail "unversioned SBOM package error: $out"

echo "image-attestations.test.sh: ok"
