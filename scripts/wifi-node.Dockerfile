# An OpenWrt rootfs with the Wi-Fi and batman-adv user space, for the hwsim lab
# (scripts/wifi-lab.sh), and `bridge` for the system harness's checks. The kernel side
# (mac80211_hwsim, batman-adv) is the host's.
ARG IMAGE
FROM ${IMAGE}
ARG PACKAGES="wpad-mbedtls wifi-scripts iw iwinfo rpcd-mod-iwinfo ucode-mod-nl80211 ucode-mod-rtnl kmod-batman-adv batctl-default ip-bridge"
# Kernel modules can't load in a build container, so their install scripts fail; the check below
# makes sure the user space arrived anyway. /tmp/resolv.conf is a mount while building. procd
# jails dnsmasq with ujail, which can't make namespaces in a container; without it, procd runs
# services unjailed. OpenWrt's download server cuts off downloads now and then, so a missing file
# means another try (three at most, 10 and 20 s apart).
RUN mkdir -p /var/lock /var/run && \
    check() { \
      for f in /usr/sbin/hostapd /usr/sbin/wpa_supplicant /usr/sbin/iw /usr/sbin/batctl /usr/sbin/bridge \
        /usr/lib/ucode/nl80211.so /usr/lib/ucode/rtnl.so /lib/netifd/proto/batadv.sh; do \
        [ -e "$f" ] || { echo "missing $f" >&2; return 1; }; \
      done; \
    } && \
    for attempt in 1 2 3 4 5; do \
      if [ -x /usr/bin/apk ]; then \
        apk update && apk add $PACKAGES; \
      else \
        opkg update && opkg install $PACKAGES; \
      fi; \
      check && break; \
      [ "$attempt" = 5 ] && exit 1; \
      echo "attempt $attempt failed; trying again" >&2; sleep $((attempt * 5)); \
    done && \
    { rm -rf /tmp/* 2>/dev/null || true; } && \
    rm /sbin/ujail
