#!/bin/sh
# uniwrt's first-boot script for zero-touch provisioning (features/adoption.md, Path B): runs
# once from /etc/uci-defaults on the first boot of an image. It holds no secrets (D-022): only
# the controller's public key and where to find it. It makes the device safe to plug in anywhere
# (a DHCP client on its LAN bridge, no DHCP server, Wi-Fi off), lets in only the controller's
# key, and installs a service that calls the controller home until it is adopted (D-102).
# The one-liner (Path D) runs it on a live device with a TOKEN: the hello carries it, which
# pre-approves the device, and the changes take effect once the script has ended. `TOKEN` is
# empty for an image's first boot, so Path B never deletes anything.

umask 077

# --- values (the controller writes these) ---
CONTROLLER_KEY='ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExampleOnlyExampleOnlyExampleOnlyExam uniwrt'
URLS='https://uniwrt.lan:443'
ROLE='ap'
TOKEN=''
# --- end of values ---

# Path D left the fetched script in /var/run (it holds the single-use token). Remove it as soon
# as this script is running: the shell reads the script through its open descriptor, so the
# rest still runs, and nothing stale (or readable by another user) stays in /var/run. On an
# image's first boot there is no TOKEN and nothing to remove. The legacy fixed name is removed
# too, in case an older one-liner left it behind.
if [ -n "$TOKEN" ]; then
	rm -f "$0" /var/run/uniwrt.sh
fi

# The controller's key, the only way in until adoption. `/etc/dropbear` is dropbear's own
# (root, 0700), and a file whose last line lacks its newline gets one before the key joins it:
# otherwise the two keys become one invalid line.
keys=/etc/dropbear/authorized_keys
mkdir -p /etc/dropbear || exit 1
chown 0:0 /etc/dropbear || exit 1
chmod 700 /etc/dropbear || exit 1
if ! grep -qxF "$CONTROLLER_KEY" "$keys" 2>/dev/null; then
	if [ -s "$keys" ] && [ -n "$(tail -c 1 "$keys")" ]; then
		echo >>"$keys" || exit 1
	fi
	(umask 077 && printf '%s\n' "$CONTROLLER_KEY" >>"$keys") || exit 1
fi
chown 0:0 "$keys" || exit 1
chmod 600 "$keys" || exit 1

# Root gets a random password that never leaves the device, so nobody logs in without the key
# (SSH or LuCI). Adoption sets one of its own, kept in the controller's vault. If it can't be
# set, abort with the password gone rather than leave root blank on a network.
password=$(hexdump -n 18 -e '18/1 "%02x"' /dev/urandom) || {
	password=''
	echo "uniwrt: cannot generate a root password" >&2
	exit 1
}
if [ -z "$password" ]; then
	password=''
	echo "uniwrt: cannot generate a root password" >&2
	exit 1
fi
if ! printf '%s\n%s\n' "$password" "$password" | passwd root >/dev/null 2>&1; then
	password=''
	echo "uniwrt: cannot set root's password" >&2
	exit 1
fi
password=''

# The uci changes below run under umask 077: capture the modes of the existing /etc/config
# files and restore them after the commit, so secrets stay private and services keep the
# configuration files they can read; only files this script creates get 0644. BusyBox has no
# `stat`, so modes come from `ls -l` as four octal digits (including setuid, setgid and sticky)
# and are applied back numerically.
config_modes=''
config_mode() {
	line=$(ls -lL "$1" 2>/dev/null) || return 1
	perm=${line%% *}
	case $perm in
	?*) ;;
	*) return 1 ;;
	esac
	perm=$(printf '%s' "${perm#?}" | cut -c1-9)
	[ ${#perm} -eq 9 ] || return 1
	owner=0 group=0 other=0 special=0
	i=1
	while [ "$i" -le 9 ]; do
		c=$(printf '%s' "$perm" | cut -c"$i")
		case $i:$c in
		1:r) owner=$((owner + 4)) ;;
		2:w) owner=$((owner + 2)) ;;
		3:x) owner=$((owner + 1)) ;;
		3:s) owner=$((owner + 1)); special=$((special + 4)) ;;
		3:S) special=$((special + 4)) ;;
		4:r) group=$((group + 4)) ;;
		5:w) group=$((group + 2)) ;;
		6:x) group=$((group + 1)) ;;
		6:s) group=$((group + 1)); special=$((special + 2)) ;;
		6:S) special=$((special + 2)) ;;
		7:r) other=$((other + 4)) ;;
		8:w) other=$((other + 2)) ;;
		9:x) other=$((other + 1)) ;;
		9:t) other=$((other + 1)); special=$((special + 1)) ;;
		9:T) special=$((special + 1)) ;;
		esac
		i=$((i + 1))
	done
	printf '%s%s%s%s' "$special" "$owner" "$group" "$other"
}

save_config_modes() {
	config_modes=$(for f in /etc/config/*; do
		[ -f "$f" ] || continue
		mode=$(config_mode "$f") || continue
		printf '%s %s\n' "${f##*/}" "$mode"
	done)
}

restore_config_modes() {
	for f in /etc/config/*; do
		[ -f "$f" ] || continue
		name=${f##*/}
		mode=''
		while read -r saved_name saved_mode; do
			if [ "$saved_name" = "$name" ]; then
				mode=$saved_mode
				break
			fi
		done <<EOF
$config_modes
EOF
		chmod "${mode:-0644}" "$f" 2>/dev/null || true
	done
}
save_config_modes

# The LAN bridge asks for an address and serves none. The device asks the DNS server its lease
# names, not its own dnsmasq: that one keeps `.lan` local and drops private answers, so it
# would never find uniwrt.lan.
uci -q batch <<'EOF'
set network.lan.proto='dhcp'
delete network.lan.ipaddr
delete network.lan.netmask
delete network.lan.ip6assign
set dhcp.lan.ignore='1'
set dhcp.lan.dhcpv6='disabled'
set dhcp.lan.ra='disabled'
set dhcp.@dnsmasq[0].localuse='0'
EOF

# Moves the WAN port to the LAN bridge, as the first apply would: any port then reaches the
# controller. On a plain or DSA device the WAN's device joins br-lan. On a swconfig switch the
# WAN's device is a CPU VLAN device (eth0.2), which must not be bridged: its user port(s) move
# into the LAN's switch_vlan(s) instead (untagged into an untagged LAN VLAN, tagged into a
# tagged one) and the WAN VLAN goes. A gateway keeps its WAN.
bridge_wan() {
	wan=$(uci -q get network.wan.device)
	[ -n "$wan" ] || return 0
	case $wan in @*) return 0 ;; esac
	bridge=''
	for section in $(uci -q show network | sed -n 's/^network\.\([^.=]*\)=device$/\1/p'); do
		[ "$(uci -q get "network.$section.name")" = br-lan ] && bridge=$section
	done
	[ -n "$bridge" ] || return 0
	case $wan in
	*.*)
		vid=${wan##*.}
		wan_vlan=''
		wan_switch=''
		for section in $(uci -q show network | sed -n 's/^network\.\([^.=]*\)=switch_vlan$/\1/p'); do
			v=$(uci -q get "network.$section.vid")
			[ -n "$v" ] || v=$(uci -q get "network.$section.vlan")
			[ "$v" = "$vid" ] || continue
			dev=$(uci -q get "network.$section.device")
			[ -n "$dev" ] || continue
			for sw in $(uci -q show network | sed -n 's/^network\.\([^.=]*\)=switch$/\1/p'); do
				if [ "$(uci -q get "network.$sw.name")" = "$dev" ]; then
					wan_vlan=$section
					wan_switch=$dev
					break 2
				fi
			done
		done
		if [ -n "$wan_vlan" ]; then
			# A swconfig VLAN's user ports are untagged; its CPU port is tagged (`0t`).
			# (If a WAN user port is tagged too, fall back to the ports no other VLAN lists.)
			wan_ports=$(uci -q get "network.$wan_vlan.ports")
			move=''
			for p in $wan_ports; do
				case $p in *t) ;; *) move="$move ${p%t}" ;; esac
			done
			if [ -z "$move" ]; then
				others=' '
				for section in $(uci -q show network | sed -n 's/^network\.\([^.=]*\)=switch_vlan$/\1/p'); do
					[ "$section" != "$wan_vlan" ] || continue
					[ "$(uci -q get "network.$section.device")" = "$wan_switch" ] || continue
					others="$others$(uci -q get "network.$section.ports") "
				done
				for p in $wan_ports; do
					base=${p%t}
					case $others in
					*" $base "* | *" ${base}t "*) continue ;;
					esac
					move="$move $base"
				done
			fi
			for section in $(uci -q show network | sed -n 's/^network\.\([^.=]*\)=switch_vlan$/\1/p'); do
				[ "$section" != "$wan_vlan" ] || continue
				[ "$(uci -q get "network.$section.device")" = "$wan_switch" ] || continue
				v=$(uci -q get "network.$section.vid")
				[ -n "$v" ] || v=$(uci -q get "network.$section.vlan")
				# Only the LAN switch_vlan(s): those whose CPU VLAN device is one of the
				# bridge's ports (`eth0.1` for VLAN 1). Never move the WAN port into other
				# VLANs such as a guest or IPTV network.
				is_lan=''
				for bp in $(uci -q get "network.$bridge.ports"); do
					case $bp in
					*.*) [ "${bp##*.}" = "$v" ] && is_lan=1 ;;
					esac
				done
				[ -n "$is_lan" ] || continue
				ports=$(uci -q get "network.$section.ports")
				tag=t
				for q in $ports; do
					case $q in *t) ;; *) tag=''; break ;; esac
				done
				current=$ports
				for p in $move; do
					case " $current " in
					*" $p "* | *" ${p}t "*) continue ;;
					esac
					current="$current $p$tag"
				done
				[ "$current" = "$ports" ] || uci set "network.$section.ports=$current"
			done
			# The WAN's CPU VLAN device must not stay in the LAN bridge either (render's
			# staging removes it); drop it from the bridge ports as a list or plain option.
			ports=$(uci -q get "network.$bridge.ports")
			kept=''
			dropped=''
			for bp in $ports; do
				if [ "$bp" = "$wan" ]; then
					dropped=1
				else
					kept="${kept:+$kept }$bp"
				fi
			done
			if [ -n "$dropped" ]; then
				uci -q del_list "network.$bridge.ports=$wan" 2>/dev/null || true
				left=$(uci -q get "network.$bridge.ports")
				still=''
				for bp in $left; do
					[ "$bp" = "$wan" ] && still=1
				done
				if [ -n "$still" ]; then
					if [ -n "$kept" ]; then
						uci -q set "network.$bridge.ports=$kept"
					else
						uci -q delete "network.$bridge.ports"
					fi
				elif [ -z "$left" ]; then
					uci -q delete "network.$bridge.ports"
				fi
			fi
			uci -q delete "network.$wan_vlan"
			uci -q delete network.wan
			uci -q delete network.wan6
			return 0
		fi
		;;
	esac
	# Not a swconfig WAN VLAN: on a plain or DSA device, a declared non-bridge device's
	# `ifname` is the physical port (else the device itself), and a dotted VLAN device's
	# parent is bridged, never the VLAN device itself.
	for section in $(uci -q show network | sed -n 's/^network\.\([^.=]*\)=device$/\1/p'); do
		[ "$(uci -q get "network.$section.name")" = "$wan" ] || continue
		t=$(uci -q get "network.$section.type")
		p=$(uci -q get "network.$section.ifname")
		if [ -n "$p" ] && [ "$t" != bridge ]; then
			wan=$p
			break
		fi
	done
	case $wan in
	*.*) wan=${wan%.*} ;;
	esac
	[ -n "$wan" ] || return 0
	uci add_list "network.$bridge.ports=$wan"
	uci -q delete network.wan
	uci -q delete network.wan6
}
if [ "$ROLE" != gateway ]; then
	bridge_wan
fi

# Wi-Fi stays off until the controller configures it.
for radio in $(uci -q show wireless | sed -n 's/^wireless\.\([^.=]*\)=wifi-device$/\1/p'); do
	uci set "wireless.$radio.disabled=1"
done

# The hostname from the label MAC (or the first port's): uniwrt-<its last 4 hex digits>.
mac=$(jsonfilter -q -i /etc/board.json -e '@.system.label_macaddr')
[ -n "$mac" ] || mac=$(cat /sys/class/net/eth0/address 2>/dev/null)
mac=$(printf '%s' "$mac" | tr -d ':' | tr 'A-F' 'a-f')
if [ ${#mac} -eq 12 ]; then
	uci set "system.@system[0].hostname=uniwrt-${mac#????????}"
fi
# The uci batch above and the edits below run under umask 077; restore the original modes of
# the existing configuration files, and make the ones this script created readable.
uci commit
restore_config_modes

# The call home. Root's alone: the file carries the one-liner's token on Path D.
mkdir -p /etc/uniwrt
chmod 700 /etc/uniwrt
(umask 077 && printf "URLS='%s'\nROLE='%s'\nTOKEN='%s'\n" "$URLS" "$ROLE" "$TOKEN" >/etc/uniwrt/ztp.conf)
chmod 600 /etc/uniwrt/ztp.conf

# The controller writes node-agent/ztp/uniwrt-hello in here.
cat >/usr/sbin/uniwrt-hello <<'HELLO'
HELLO
chmod 755 /usr/sbin/uniwrt-hello

cat >/etc/init.d/uniwrt-hello <<'SERVICE'
#!/bin/sh /etc/rc.common
# Calls the uniwrt controller home until it adopts this device.
START=99
USE_PROCD=1

start_service() {
	procd_open_instance
	procd_set_param command /usr/sbin/uniwrt-hello
	procd_close_instance
}
SERVICE
chmod 755 /etc/init.d/uniwrt-hello
/etc/init.d/uniwrt-hello enable
if [ -z "$TOKEN" ]; then
	# The first boot: procd listed /etc/rc.d before this ran, so start it now.
	/etc/init.d/uniwrt-hello start
	exit 0
fi

# The one-liner on a live device: name the host key the controller will pin, then apply the
# changes and call home once the shell that ran this is done. The new address cuts its session,
# so the reload runs in its own session, deaf to the hangup.
fingerprint=$(dropbearkey -y -f /etc/dropbear/dropbear_ed25519_host_key 2>/dev/null |
	sed -n 's/^Fingerprint: //p')
echo "uniwrt: this device calls the controller home in a moment. Its host key is"
echo "uniwrt:   ${fingerprint:-unknown}"
echo "uniwrt: the controller shows the same one. This session ends once the network reloads."
if command -v setsid >/dev/null 2>&1; then
	setsid sh -c 'trap "" HUP; sleep 3; reload_config; sleep 10; /etc/init.d/uniwrt-hello start' \
		</dev/null >/dev/null 2>&1 &
else
	sh -c 'trap "" HUP; sleep 3; reload_config; sleep 10; /etc/init.d/uniwrt-hello start' \
		</dev/null >/dev/null 2>&1 &
fi
exit 0
