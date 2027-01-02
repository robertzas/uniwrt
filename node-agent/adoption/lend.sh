#!/bin/sh
# Lends the gateway's adoption port to a network for a moment (features/adoption.md, Path C;
# D-107): a device adopted on the port takes its lease on the site's LAN, the controller
# reaches it there, and the port goes back to the segment by itself. Nothing in uci changes:
# the segment goes down (`ifdown`, which frees the port: netifd's `remove_device` leaves a
# configured port where it is), netifd adds the port to the interface's bridge (`add_device`,
# its VLAN untagged where the bridge filters VLANs), and giving it back takes it out again and
# brings the segment up (`ifup`). A reboot restores the segment too. Checked on 24.10 and 25.12
# in the system harness.
#
#   lend <port> <interface> <seconds>   moves the port into <interface>'s bridge and watches it
#                                       in its own session; prints `lent`, or `busy`
#   keep <port>                         the lend lasts until the link goes down; prints `kept`
#   end <port>                          gives the port back now; prints `ended`
#
# The watcher gives the port back once <seconds> have passed (unless kept), or once the link
# has been down for DOWN seconds: a node's own reload may bounce it for a moment. The state file
# names its owning watcher's PID; a lend clears state whose owner is gone, cleans up before the
# watcher is detached if anything fails, and prints `lent` only once the watcher has claimed it,
# so a dropped login leaves no port stuck busy.

umask 077
DOWN=10
POLL=2
SEGMENT=uw_adopt
STATE=/var/run/uniwrt-lend

name_ok() {
	case $1 in '' | *[!A-Za-z0-9._-]*) return 1 ;; esac
}

call() { # <interface> <add_device|remove_device> <port>
	ubus call "network.interface.$1" "$2" "{\"name\":\"$3\"}"
}

# The monotonic seconds of /proc/uptime (unaffected by wall-clock steps).
uptime_s() {
	read -r up _ </proc/uptime
	echo "${up%.*}"
}

# Writes a state line atomically: a reader never sees a truncated file, and a failed write keeps
# the previous state.
put_state() { # <port> <line>
	tmp="$STATE/$1.tmp.$$"
	if (umask 077 && printf '%s\n' "$2" >"$tmp") && mv -f "$tmp" "$STATE/$1"; then
		return 0
	fi
	rm -f "$tmp"
	return 1
}

# Whether `pid` is still the process this script started for `port`: a watcher (`watch <port>`) or
# a lend still setting up (`lend <port>`). A dead PID, or one reused by another process, isn't.
owner_alive() { # <pid> <port>
	case $1 in '' | *[!0-9]*) return 1 ;; esac
	kill -0 "$1" 2>/dev/null || return 1
	if [ -r "/proc/$1/cmdline" ]; then
		cmd=$(tr '\0' ' ' <"/proc/$1/cmdline" 2>/dev/null)
		case $cmd in
		*" watch $2 "* | *" lend $2 "*) return 0 ;;
		esac
		return 1
	fi
	return 0
}

give_back() { # <port> <interface>
	call "$2" remove_device "$1"
	ifup "$SEGMENT"
	rm -f "$STATE/$1"
	logger -t uniwrt "the adoption port $1 is back on $SEGMENT"
}

cleanup_lend() {
	if [ -n "$claimed" ]; then
		claimed=''
		if [ -n "$touched" ]; then
			give_back "$port" "$interface"
		else
			rm -f "$STATE/$port"
		fi
	fi
}

watch() { # <port> <interface>
	# Claim the state: its fourth field is the owning watcher's PID. The lend waits for this
	# before it publishes `lent`, and a lend that finds a dead owner clears the stale state.
	read -r mode until _ <"$STATE/$1" 2>/dev/null || return 0
	case $mode in until | kept) ;; *) return 1 ;; esac
	put_state "$1" "$mode $until $2 $$" || return 1
	down=0
	while [ -f "$STATE/$1" ]; do
		sleep "$POLL"
		read -r mode until _ owner <"$STATE/$1" 2>/dev/null || break
		if [ "$owner" != "$$" ]; then
			break
		fi
		case $until in '' | *[!0-9]*) until=0 ;; esac
		if [ "$mode" = until ] && [ "$(uptime_s)" -ge "$until" ]; then
			give_back "$1" "$2"
			return
		fi
		if [ "$(cat "/sys/class/net/$1/carrier" 2>/dev/null)" = 1 ]; then
			down=0
		else
			down=$((down + POLL))
			if [ "$down" -ge "$DOWN" ]; then
				give_back "$1" "$2"
				return
			fi
		fi
	done
}

command=$1
port=$2
name_ok "$port" || {
	echo "bad port" >&2
	exit 2
}
case $command in
lend)
	interface=$3
	seconds=$4
	name_ok "$interface" || {
		echo "bad interface" >&2
		exit 2
	}
	case $seconds in '' | *[!0-9]*) echo "bad seconds" >&2 && exit 2 ;; esac
	mkdir -p "$STATE" || {
		echo "cannot create $STATE" >&2
		exit 1
	}
	chmod 700 "$STATE" || exit 1
	claimed=''
	touched=''
	trap cleanup_lend EXIT
	trap 'exit 129' HUP
	trap 'exit 130' INT
	trap 'exit 143' TERM
	if [ -f "$STATE/$port" ]; then
		read -r _ _ old_interface old_owner <"$STATE/$port" 2>/dev/null || {
			old_interface=''
			old_owner=''
		}
		if owner_alive "$old_owner" "$port"; then
			echo busy
			exit 0
		fi
		# The state's owner is gone, so no watcher will give the port back: restore it (when
		# the state names its interface) and clear the stale state before lending again.
		if [ -n "$old_interface" ]; then
			give_back "$port" "$old_interface"
		else
			rm -f "$STATE/$port"
		fi
	fi
	put_state "$port" "until $(($(uptime_s) + seconds)) $interface $$" || {
		echo "cannot write $STATE/$port" >&2
		exit 1
	}
	claimed=1
	touched=1
	ifdown "$SEGMENT"
	call "$interface" add_device "$port"
	# 24.10's netifd takes the port it adds for absent until the kernel reports it again, and
	# ifdown has just set it down.
	ip link set "$port" up
	# netifd answers before the port moves, and answers alike when it can't move it.
	tries=10
	until master=$(readlink "/sys/class/net/$port/master") && [ "${master##*/}" != br-adopt ]; do
		tries=$((tries - 1))
		if [ "$tries" -le 0 ]; then
			echo "netifd did not move $port" >&2
			exit 1
		fi
		sleep 1
	done
	logger -t uniwrt "the adoption port $port is lent to $interface for $seconds s"
	# The watcher runs this script again (the controller writes it to $STATE) in a session of its
	# own where setsid exists, which outlives the login that started it. It claims the state with
	# its own PID; only once it has is the lend published as `lent`.
	if command -v setsid >/dev/null 2>&1; then
		setsid sh "$0" watch "$port" "$interface" </dev/null >/dev/null 2>&1 &
	else
		sh "$0" watch "$port" "$interface" </dev/null >/dev/null 2>&1 &
	fi
	started=''
	attempt=0
	while [ "$attempt" -lt 2000 ]; do
		read -r _ _ _ owner <"$STATE/$port" 2>/dev/null || owner=''
		if [ -n "$owner" ] && [ "$owner" != "$$" ] && owner_alive "$owner" "$port"; then
			started=1
			break
		fi
		attempt=$((attempt + 1))
		case $attempt in
		100 | 200 | 400 | 800 | 1600) sleep 1 ;;
		esac
	done
	if [ -z "$started" ]; then
		echo "the watcher did not start" >&2
		exit 1
	fi
	claimed=''
	touched=''
	trap - EXIT HUP INT TERM
	echo lent
	;;
watch)
	trap '' HUP
	watch "$port" "$3"
	;;
keep)
	read -r _ _ interface owner <"$STATE/$port" 2>/dev/null || {
		echo "$port is not lent" >&2
		exit 1
	}
	if ! owner_alive "$owner" "$port"; then
		give_back "$port" "$interface"
		echo "$port is not lent" >&2
		exit 1
	fi
	put_state "$port" "kept 0 $interface $owner" || {
		echo "cannot write $STATE/$port" >&2
		exit 1
	}
	echo kept
	;;
end)
	read -r _ _ interface _ <"$STATE/$port" 2>/dev/null || {
		echo ended
		exit 0
	}
	give_back "$port" "$interface"
	echo ended
	;;
*)
	echo "unknown command" >&2
	exit 2
	;;
esac
