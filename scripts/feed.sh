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
#                                         against their SHA256SUMS, into OUT/<family>/ by package.sh's names
#   scripts/feed.sh build IN OUT          IN/<family>/'s packages as the feed in OUT:
#                                         apk/<family>/packages.adb, ipk/<family>/Packages{,.gz,.sig}, keys/
#     FEED_APK_KEY, FEED_USIGN_KEY: the secret keys' files; FEED_KEYS: the public keys' directory
#     (packaging/openwrt/keys), which the secret keys must match
set -euo pipefail
caller=$PWD
# package.sh's functions (pkg_version) and its pinned Alpine; it changes to the repository's root.
# shellcheck source=scripts/package.sh
source "$(dirname "${BASH_SOURCE[0]}")/package.sh"
ROOT=$PWD
cd "$caller"

# usign (OpenWrt 24.10's), pinned by digest.
OPENWRT=openwrt/rootfs:x86-64-24.10.8@sha256:9972a4b4747cd136abd597475d7b88c51a49fd849d0d53f069a2f4bf446061b9
REPO=robertzas/uniwrt
FAMILIES=(aarch64 armv7 x86_64)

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

# PKGS VERSION OUT: release assets named after their family.
assets() {
  local pkgs=$1 out=$3 version family n=0
  version=$(pkg_version "$2")
  mkdir -p "$out"
  for family in "${FAMILIES[@]}"; do
    [[ -d $pkgs/$family ]] || continue
    cp "$pkgs/$family/uniwrt-$version.apk" "$out/uniwrt-$version-openwrt-$family.apk"
    cp "$pkgs/$family/uniwrt_${version}_all.ipk" "$out/uniwrt-$version-openwrt-$family.ipk"
    n=$((n + 1))
  done
  ((n > 0)) || die "no family's packages in $pkgs"
}

# DIR VERSION OUT: one release's assets (in DIR) into OUT/<family>/ by package.sh's names.
place() {
  local dir=$1 version=$2 out=$3 family
  for family in "${FAMILIES[@]}"; do
    [[ -f $dir/uniwrt-$version-openwrt-$family.apk ]] || continue
    mkdir -p "$out/$family"
    cp "$dir/uniwrt-$version-openwrt-$family.apk" "$out/$family/uniwrt-$version.apk"
    cp "$dir/uniwrt-$version-openwrt-$family.ipk" "$out/$family/uniwrt_${version}_all.ipk"
  done
}

# OUT [COUNT]: the newest releases with packages, downloaded and checked.
releases() {
  local out=$1 count=${2:-3} found=0 tag tmp f
  tmp=$(mktemp -d)
  # shellcheck disable=SC2064 # expanded now, on purpose
  trap "rm -rf '$tmp'" RETURN
  while read -r tag; do
    mkdir -p "$tmp/$tag"
    gh release download "$tag" --repo "$REPO" --dir "$tmp/$tag" \
      --pattern 'uniwrt-*-openwrt-*' --pattern SHA256SUMS
    (cd "$tmp/$tag" && sha256sum --quiet --check --ignore-missing SHA256SUMS) ||
      die "$tag: a package doesn't match SHA256SUMS"
    # Every package downloaded must be listed: --ignore-missing would pass one that isn't.
    for f in "$tmp/$tag"/uniwrt-*-openwrt-*; do
      grep -q " ${f##*/}$" "$tmp/$tag/SHA256SUMS" || die "$tag: ${f##*/} isn't in SHA256SUMS"
    done
    place "$tmp/$tag" "${tag#v}" "$out"
    echo "$tag"
    found=$((found + 1))
    ((found < count)) || break
  done < <(gh api "repos/$REPO/releases?per_page=100" --jq '.[] | select((.draft or .prerelease) | not)
    | select(any(.assets[]; .name | contains("-openwrt-"))) | .tag_name')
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
    [[ -d $in/$family ]] || continue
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
  # shellcheck disable=SC2064 # expanded now, on purpose
  trap "rm -rf '$key_dir'" RETURN
  (umask 077 && cp "$FEED_APK_KEY" "$key_dir/apk.pem" && cp "$FEED_USIGN_KEY" "$key_dir/usign.sec")
  cp "$keys/uniwrt.usign.pub" "$key_dir/"
  # apk's index: the packages are unsigned, so mkndx is told to take them as they are.
  docker run --rm --network none --user "$(id -u):$(id -g)" -v "$key_dir:/k:ro" -v "$out:/out" \
    -e FAMILIES="${families[*]}" "$ALPINE" /bin/sh -euc '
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
  echo "feed: $out (${families[*]})"
}

# Sourced by scripts/feed.test.sh for its functions.
[[ ${BASH_SOURCE[0]} == "$0" ]] || return 0

(($# >= 1)) || die "usage: scripts/feed.sh keys|assets|releases|build …"
cmd=$1
shift
case $cmd in
keys) (($# == 1)) || die "usage: scripts/feed.sh keys DIR" && keys "$@" ;;
assets) (($# == 3)) || die "usage: scripts/feed.sh assets PKGS VERSION OUT" && assets "$@" ;;
releases) (($# >= 1 && $# <= 2)) || die "usage: scripts/feed.sh releases OUT [COUNT]" && releases "$@" ;;
build) (($# == 2)) || die "usage: scripts/feed.sh build IN OUT" && build "$@" ;;
*) die "unknown command: $cmd (keys, assets, releases, build)" ;;
esac
