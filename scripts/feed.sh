#!/usr/bin/env bash
# The controller's signed OpenWrt feed (D-164, D-165; BUILD.md, OpenWrt packages). The packages
# themselves are unsigned (they're built on every commit, without the keys): the signed indexes
# carry each package's hash (apk's packages.adb, opkg's Packages with its usign Packages.sig).
# Usage:
#   scripts/feed.sh keys DIR              a new key pair per format: DIR/apk.pem and DIR/usign.sec
#                                         (secret), DIR/uniwrt.pem and DIR/uniwrt.usign.pub (public)
#   scripts/feed.sh assets PKGS VERSION OUT
#                                         package.sh's PKGS/<family>/ as release assets in OUT:
#                                         uniwrt-VERSION-openwrt-<family>.apk and .ipk
#   scripts/feed.sh releases OUT [COUNT]  the newest COUNT (3) releases that have them, checked
#                                         against their SHA256SUMS and release provenance
#                                         attestations, into OUT/<family>/ by package.sh's names
#   scripts/feed.sh build IN OUT          IN/<family>/'s packages as the feed in OUT:
#                                         apk/<family>/packages.adb, ipk/<family>/Packages{,.gz,.sig}, keys/
#     FEED_APK_KEY, FEED_USIGN_KEY: the secret keys' files; FEED_KEYS: the public keys' directory
#     (packaging/openwrt/keys), which the secret keys must match
#   scripts/feed.sh verify FEED           checks a built feed: its keys, all three families and
#                                         both formats, the apk index and usign signatures, each
#                                         apk package against the signed index's hash, and the ipk
#                                         stanza hashes and sizes
set -euo pipefail
caller=$PWD
# package.sh's functions (pkg_version) and its pinned Alpine; it changes to the repository's root.
# shellcheck source=scripts/package.sh
source "$(dirname "${BASH_SOURCE[0]}")/package.sh"
ROOT=$PWD
cd "$caller"

# usign (OpenWrt 24.10's), pinned by digest in scripts/pins.sh.
OPENWRT=$(openwrt_image 24.10.8)
REPO=robertzas/uniwrt
FAMILIES=(aarch64 armv7 x86_64)

# Temporary directories are cleaned at exit: a RETURN trap leaks across function returns, and
# `exit` in die() skips it, leaving copied signing keys behind.
cleanup_dirs=()
cleanup() {
  local dir
  for dir in "${cleanup_dirs[@]}"; do rm -rf "$dir"; done
  cleanup_dirs=()
}
trap cleanup EXIT

die() {
  echo "feed.sh: $*" >&2
  exit 1
}

# DIR: a new key pair for each format.
keys() {
  local dir=$1
  mkdir -p "$dir"
  dir=$(realpath "$dir")
  [[ ! -e $dir/apk.pem && ! -e $dir/usign.sec ]] || die "$dir already holds keys"
  (umask 077 && openssl ecparam -name prime256v1 -genkey -noout -out "$dir/apk.pem")
  openssl pkey -in "$dir/apk.pem" -pubout -out "$dir/uniwrt.pem"
  docker run --rm --network none --user "$(id -u):$(id -g)" -v "$dir:/k" "$OPENWRT" \
    /bin/sh -euc 'umask 077; usign -G -s /k/usign.sec -p /k/uniwrt.usign.pub -c "uniwrt feed"'
  chmod 0644 "$dir/uniwrt.usign.pub"
  echo "usign fingerprint: $(fingerprint "$dir/uniwrt.usign.pub")"
}

# PUB: a usign public key's fingerprint, the name opkg-key keeps it under in /etc/opkg/keys.
fingerprint() {
  sed -n 2p "$1" | base64 -d | od -An -tx1 -j2 -N8 | tr -d ' \n'
}

# PKGS VERSION OUT: release assets named after their family. Every recipe requires all three
# families and both formats, so a release can never ship a partial feed.
assets() {
  local pkgs=$1 out=$3 version family
  version=$(pkg_version "$2")
  mkdir -p "$out"
  for family in "${FAMILIES[@]}"; do
    [[ -f $pkgs/$family/uniwrt-$version.apk ]] ||
      die "missing $family apk ($pkgs/$family/uniwrt-$version.apk)"
    [[ -f $pkgs/$family/uniwrt_${version}_all.ipk ]] ||
      die "missing $family ipk ($pkgs/$family/uniwrt_${version}_all.ipk)"
    cp "$pkgs/$family/uniwrt-$version.apk" "$out/uniwrt-$version-openwrt-$family.apk"
    cp "$pkgs/$family/uniwrt_${version}_all.ipk" "$out/uniwrt-$version-openwrt-$family.ipk"
  done
}

# DIR VERSION OUT: one release's assets (in DIR) into OUT/<family>/ by package.sh's names.
place() {
  local dir=$1 version=$2 out=$3 family
  for family in "${FAMILIES[@]}"; do
    [[ -f $dir/uniwrt-$version-openwrt-$family.apk && -f $dir/uniwrt-$version-openwrt-$family.ipk ]] ||
      die "$version: missing the $family apk or ipk"
    mkdir -p "$out/$family"
    cp "$dir/uniwrt-$version-openwrt-$family.apk" "$out/$family/uniwrt-$version.apk"
    cp "$dir/uniwrt-$version-openwrt-$family.ipk" "$out/$family/uniwrt_${version}_all.ipk"
  done
}

# FILE: verifies the file's GitHub release provenance attestation from this repository's CI on
# main. Used before re-signing an older release's packages into a new feed.
verify_attestation() {
  local f=$1
  gh attestation verify "$f" --repo "$REPO" \
    --signer-workflow "$REPO/.github/workflows/ci.yml" --source-ref refs/heads/main >/dev/null ||
    die "${f##*/} has no valid release provenance attestation"
}

# OUT [COUNT]: the newest releases with packages, downloaded and checked.
releases() {
  local out=$1 count=${2:-3} found=0 tag tmp f
  tmp=$(mktemp -d)
  cleanup_dirs+=("$tmp")
  while read -r tag; do
    mkdir -p "$tmp/$tag"
    gh release download "$tag" --repo "$REPO" --dir "$tmp/$tag" --clobber \
      --pattern 'uniwrt-*-openwrt-*' --pattern SHA256SUMS
    (cd "$tmp/$tag" && sha256sum --quiet --check --ignore-missing SHA256SUMS) ||
      die "$tag: a package doesn't match SHA256SUMS"
    # Every package downloaded must be listed: --ignore-missing would pass one that isn't.
    for f in "$tmp/$tag"/uniwrt-*-openwrt-*; do
      grep -q " ${f##*/}$" "$tmp/$tag/SHA256SUMS" || die "$tag: ${f##*/} isn't in SHA256SUMS"
      verify_attestation "$f"
    done
    # All three families, in both formats, must be there for every release the feed takes.
    for family in "${FAMILIES[@]}"; do
      for ext in apk ipk; do
        f="$tmp/$tag/uniwrt-${tag#v}-openwrt-$family.$ext"
        [[ -f $f ]] || die "$tag: missing ${f##*/} (all families and both formats are required)"
      done
    done
    place "$tmp/$tag" "${tag#v}" "$out"
    echo "$tag"
    found=$((found + 1))
    ((found < count)) || break
  done < <(gh api "repos/$REPO/releases?per_page=100" --jq '.[] | select((.draft or .prerelease) | not)
    | select(any(.assets[]; .name | contains("-openwrt-"))) | .tag_name')
  rm -rf "$tmp"
  ((found > 0)) || die "no release has OpenWrt packages"
}

# FILE: opkg's index stanza for an ipk.
ipk_stanza() {
  local f=$1
  tar -xzOf "$f" ./control.tar.gz | tar -xzOf - ./control | sed '/^$/d'
  echo "Filename: ${f##*/}"
  echo "Size: $(stat -c %s "$f")"
  echo "SHA256sum: $(sha256sum "$f" | cut -d' ' -f1)"
  echo
}

# IN OUT: the signed feed.
build() {
  local in=$1 out=$2 keys=${FEED_KEYS:-$ROOT/packaging/openwrt/keys} family f n=0 families=()
  [[ -f ${FEED_APK_KEY:-} && -f ${FEED_USIGN_KEY:-} ]] ||
    die "FEED_APK_KEY and FEED_USIGN_KEY must name the secret keys' files"
  [[ -f $keys/uniwrt.pem && -f $keys/uniwrt.usign.pub ]] || die "no public keys in $keys"
  [[ $(openssl pkey -in "$FEED_APK_KEY" -pubout) == "$(openssl pkey -pubin -in "$keys/uniwrt.pem")" ]] ||
    die "FEED_APK_KEY isn't the secret half of $keys/uniwrt.pem"
  [[ ! -e $out ]] || die "$out exists"
  mkdir -p "$out/keys"
  out=$(realpath "$out")
  cp "$keys/uniwrt.pem" "$keys/uniwrt.usign.pub" "$out/keys/"
  for family in "${FAMILIES[@]}"; do
    [[ -d $in/$family ]] || die "$in/$family is missing (all families: ${FAMILIES[*]})"
    families+=("$family")
    mkdir -p "$out/apk/$family" "$out/ipk/$family"
    shopt -s nullglob
    local apks=("$in/$family"/uniwrt-*.apk) ipks=("$in/$family"/uniwrt_*_all.ipk)
    shopt -u nullglob
    ((${#apks[@]} > 0 && ${#ipks[@]} > 0)) || die "$in/$family lacks an apk or an ipk"
    cp "${apks[@]}" "$out/apk/$family/"
    cp "${ipks[@]}" "$out/ipk/$family/"
    while read -r f; do
      ipk_stanza "$f"
    done < <(printf '%s\n' "$out/ipk/$family"/*.ipk | sort -V) >"$out/ipk/$family/Packages"
    gzip -9nc "$out/ipk/$family/Packages" >"$out/ipk/$family/Packages.gz"
    n=$((n + 1))
  done
  ((n > 0)) || die "no family's packages in $in"
  local key_dir
  key_dir=$(mktemp -d)
  cleanup_dirs+=("$key_dir")
  (umask 077 && cp "$FEED_APK_KEY" "$key_dir/apk.pem" && cp "$FEED_USIGN_KEY" "$key_dir/usign.sec")
  cp "$keys/uniwrt.usign.pub" "$key_dir/"
  # apk's index: the packages are unsigned, so mkndx is told to take them as they are.
  docker run --rm --network none --user "$(id -u):$(id -g)" -v "$key_dir:/k:ro" -v "$out:/out" \
    -e FAMILIES="${families[*]}" "$ALPINE_IMAGE" /bin/sh -euc '
      for family in $FAMILIES; do
        cd "/out/apk/$family"
        apk mkndx --allow-untrusted --sign-key /k/apk.pem --description "uniwrt ($family)" \
          --output packages.adb ./*.apk >/dev/null
      done'
  # opkg's: Packages signed, the signature checked against the published key.
  docker run --rm --network none --user "$(id -u):$(id -g)" -v "$key_dir:/k:ro" -v "$out:/out" \
    -e FAMILIES="${families[*]}" "$OPENWRT" /bin/sh -euc '
      for family in $FAMILIES; do
        cd "/out/ipk/$family"
        usign -S -m Packages -s /k/usign.sec -x Packages.sig
        usign -V -q -m Packages -p /k/uniwrt.usign.pub
      done' || die "FEED_USIGN_KEY isn't the secret half of $keys/uniwrt.usign.pub"
  rm -rf "$key_dir"
  echo "feed: $out (${families[*]})"
}

# FEED: checks a built feed before it is published. All three families and both formats must be
# present; the keys must be the committed public keys; the apk index and the usign signatures
# must verify with them and each apk package must match the signed index's hash; the ipk index
# must match its gzip and each package's SHA-256 and size.
verify() {
  local feed=$1 keys=${FEED_KEYS:-$ROOT/packaging/openwrt/keys} family f fname size sum
  [[ -d $feed/apk && -d $feed/ipk && -d $feed/keys ]] || die "$feed isn't a feed"
  [[ -f $keys/uniwrt.pem && -f $keys/uniwrt.usign.pub ]] || die "no public keys in $keys"
  cmp -s "$feed/keys/uniwrt.pem" "$keys/uniwrt.pem" || die "$feed/keys/uniwrt.pem isn't the published key"
  cmp -s "$feed/keys/uniwrt.usign.pub" "$keys/uniwrt.usign.pub" ||
    die "$feed/keys/uniwrt.usign.pub isn't the published key"
  for family in "${FAMILIES[@]}"; do
    [[ -f $feed/apk/$family/packages.adb ]] || die "$feed lacks the $family apk index"
    [[ -f $feed/ipk/$family/Packages && -f $feed/ipk/$family/Packages.gz &&
      -f $feed/ipk/$family/Packages.sig ]] || die "$feed lacks the $family ipk index or signature"
    gzip -t "$feed/ipk/$family/Packages.gz" || die "$feed/ipk/$family/Packages.gz is corrupt"
    gzip -dc "$feed/ipk/$family/Packages.gz" | cmp -s - "$feed/ipk/$family/Packages" ||
      die "$feed/ipk/$family/Packages.gz isn't Packages"
    # Each ipk must be listed in Packages with its size and SHA-256, and every listed package
    # must be present.
    local listed=0
    while read -r fname size sum; do
      f="$feed/ipk/$family/$fname"
      [[ -f $f ]] || die "$feed/ipk/$family: Packages names missing $fname"
      [[ $(stat -c %s "$f") == "$size" ]] || die "$feed/ipk/$family/$fname: size differs from Packages"
      [[ $(sha256sum "$f" | cut -d' ' -f1) == "$sum" ]] ||
        die "$feed/ipk/$family/$fname: SHA-256 differs from Packages"
      listed=$((listed + 1))
    done < <(awk '/^Filename: /{f=$2} /^Size: /{s=$2} /^SHA256sum: /{print f, s, $2}' "$feed/ipk/$family/Packages")
    ((listed > 0)) || die "$feed/ipk/$family/Packages lists no packages"
    for f in "$feed/ipk/$family"/*.ipk; do
      [[ -f $f ]] || die "$feed/ipk/$family has no packages"
      grep -q "^Filename: ${f##*/}$" "$feed/ipk/$family/Packages" ||
        die "$feed/ipk/$family/${f##*/} isn't listed in Packages"
    done
  done
  docker run --rm --network none -v "$(realpath "$feed"):/feed:ro" -e FAMILIES="${FAMILIES[*]}" \
    "$ALPINE_IMAGE" /bin/sh -euc '
      for family in $FAMILIES; do
        dir="/feed/apk/$family"
        apk --keys-dir /feed/keys verify "$dir/packages.adb" >/dev/null
        apk adbdump "$dir/packages.adb" | awk "
          /^  - name: / { name = \$3 }
          /^    version: / { version = \$2 }
          /^    hashes: / { hash = \$2 }
          /^    file-size: / { print name, version, hash, \$2 }
        " >/tmp/packages
        test -s /tmp/packages
        awk "{ print \$1 \"-\" \$2 \".apk\" }" /tmp/packages | sort >/tmp/listed
        (cd "$dir" && ls ./*.apk | sed "s|^\./||" | sort) >/tmp/files
        cmp /tmp/listed /tmp/files
        # Each package must match its entry in the signed index: its hash is present, its file
        # size matches, and installing it into a fresh root (with its scripts off) makes apk
        # verify its content hashes against the index. The adbdump list alone only checks names.
        echo "$dir/packages.adb" >/tmp/repos
        n=0
        while read -r name version hash size; do
          test "${#hash}" -ge 32
          file="$dir/$name-$version.apk"
          test "$(stat -c %s "$file")" = "$size" ||
            { echo "$file: size differs from the signed index" >&2; exit 1; }
          n=$((n + 1))
          root="/tmp/root-$n"
          mkdir -p "$root"
          apk --root "$root" --initdb --keys-dir /feed/keys \
            --repositories-file /tmp/repos --no-network add --scripts=no "$name=$version" >/dev/null
          rm -rf "$root"
        done </tmp/packages
      done' || die "$feed: the apk index or its packages are invalid"
  docker run --rm --network none -v "$(realpath "$feed"):/feed:ro" -e FAMILIES="${FAMILIES[*]}" \
    "$OPENWRT" /bin/sh -euc '
      for family in $FAMILIES; do
        usign -V -q -m "/feed/ipk/$family/Packages" -p /feed/keys/uniwrt.usign.pub
      done' || die "$feed: the usign signature doesn't verify"
  echo "feed verified: $feed (${FAMILIES[*]})"
}

# Sourced by scripts/feed.test.sh for its functions.
[[ ${BASH_SOURCE[0]} == "$0" ]] || return 0

(($# >= 1)) || die "usage: scripts/feed.sh keys|assets|releases|build|verify …"
cmd=$1
shift
case $cmd in
keys) (($# == 1)) || die "usage: scripts/feed.sh keys DIR" && keys "$@" ;;
assets) (($# == 3)) || die "usage: scripts/feed.sh assets PKGS VERSION OUT" && assets "$@" ;;
releases) (($# >= 1 && $# <= 2)) || die "usage: scripts/feed.sh releases OUT [COUNT]" && releases "$@" ;;
build) (($# == 2)) || die "usage: scripts/feed.sh build IN OUT" && build "$@" ;;
verify) (($# == 1)) || die "usage: scripts/feed.sh verify FEED" && verify "$@" ;;
*) die "unknown command: $cmd (keys, assets, releases, build, verify)" ;;
esac
