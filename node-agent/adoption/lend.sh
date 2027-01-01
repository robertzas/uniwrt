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
#   reconcile                           gives back any lend whose watcher is gone
#
# The watcher gives the port back once <seconds> have passed (unless kept), or once the link
# has been down for DOWN seconds: a node's own reload may bounce it for a moment. The state file
# names its owning watcher's PID; a lend clears state whose owner is gone, cleans up before the
# watcher is detached if anything fails, and prints `lent` only once the watcher has claimed it,
# so a dropped login leaves no port stuck busy. State changes are serialized with a lock. Giving
# the port back is verified (the port is back in br-adopt) before the state is removed: a failed
# removal or ifup keeps the state for a retry, and `reconcile` recovers a lend whose watcher was
# killed before the controller's next check of the segment.

umask 077
DOWN=10
POLL=2
SEGMENT=uw_adopt
STATE=/var/run/uniwrt-lend
LOCK=${STATE}.lock
locked=''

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

# Serializes state transitions. Callers hold it only for one operation (never while sleeping
# through a lend), so a signal can hand it to cleanup and a concurrent lend/keep/end sees a
# consistent state.
lock() {
	mkdir -p "$STATE" || return 1
	exec 9>"$LOCK" || return 1
	flock 9 || return 1
	locked=1
}

unlock() {
	exec 9>&-
	locked=''
}

# Gives the port back to the adoption segment, checking that it is back in br-adopt before
# removing the state; on failure the state stays for a retry or reconcile.
give_back() { # <port> <interface>
	bad=''
	call "$2" remove_device "$1" >/dev/null 2>&1 || bad=1
	ifup "$SEGMENT" >/dev/null 2>&1 || bad=1
	if [ -z "$bad" ]; then
		tries=10
		while :; do
			master=$(readlink "/sys/class/net/$1/master" 2>/dev/null)
			[ "${master##*/}" = br-adopt ] && break
			tries=$((tries - 1))
			if [ "$tries" -le 0 ]; then
				bad=1
				break
			fi
			sleep 1
		done
	fi
	if [ -n "$bad" ]; then
		logger -t uniwrt "the adoption port $1 did not return to $SEGMENT yet"
		return 1
	fi
	rm -f "$STATE/$1"
	logger -t uniwrt "the adoption port $1 is back on $SEGMENT"
}

# Gives back the lend this process claimed if it is still ours (on a failed lend setup or a
# watcher's TERM/EXIT). A failed give_back keeps the state, so reconcile or the next lend can
# try again.
cleanup_lend() {
	if [ -n "$claimed" ]; then
		claimed=''
		if [ -n "$touched" ]; then
			if [ -n "${locked:-}" ] || lock; then
				give_back "$port" "$interface" || true
				unlock
			fi
		else
			rm -f "$STATE/$port"
		fi
	fi
}

watch_cleanup() {
	[ -f "$STATE/$port" ] || return 0
	read -r _ _ _ owner <"$STATE/$port" 2>/dev/null || return 0
	[ "$owner" = "$$" ] || return 0
	if [ -n "${locked:-}" ] || lock; then
		read -r _ _ _ owner <"$STATE/$port" 2>/dev/null || {
			unlock
			return 0
		}
		if [ "$owner" = "$$" ]; then
			give_back "$port" "$interface" || true
		fi
		unlock
	fi
}

watch() { # <port> <interface>
	# Claim the state: its fourth field is the owning watcher's PID. The lend waits for this
	# before it publishes `lent`, and a lend that finds a dead owner clears the stale state.
	lock || return 1
	read -r mode until _ <"$STATE/$1" 2>/dev/null || {
		unlock
		return 0
	}
	case $mode in until | kept) ;; *)
		unlock
		return 1
		;;
	esac
	if ! put_state "$1" "$mode $until $2 $$"; then
		unlock
		return 1
	fi
	unlock
	down=0
	while [ -f "$STATE/$1" ]; do
		sleep "$POLL"
		read -r mode until _ owner <"$STATE/$1" 2>/dev/null || break
		if [ "$owner" != "$$" ]; then
			break
		fi
		case $until in '' | *[!0-9]*) until=0 ;; esac
		due=''
		if [ "$mode" = until ] && [ "$(uptime_s)" -ge "$until" ]; then
			due=1
		fi
		if [ "$(cat "/sys/class/net/$1/carrier" 2>/dev/null)" = 1 ]; then
			down=0
		else
			down=$((down + POLL))
			[ "$down" -lt "$DOWN" ] || due=1
		fi
		[ -n "$due" ] || continue
		# Re-check under the lock: end or keep may have raced us.
		( lock || exit 1
		  read -r mode until _ owner <"$STATE/$1" 2>/dev/null || exit 0
		  [ "$owner" = "$$" ] || exit 0
		  case $until in '' | *[!0-9]*) until=0 ;; esac
		  due=''
		  if [ "$mode" = until ] && [ "$(uptime_s)" -ge "$until" ]; then due=1; fi
		  if [ "$(cat "/sys/class/net/$1/carrier" 2>/dev/null)" != 1 ] && [ "$down" -ge "$DOWN" ]; then
			due=1
		  fi
		  [ -n "$due" ] || exit 0
		  give_back "$1" "$2" || exit 2
		  exit 3
		)
		case $? in
		0 | 3) return 0 ;;
		esac
	done
}

command=$1
port=${2:-}
if [ "$command" != reconcile ]; then
	name_ok "$port" || {
		echo "bad port" >&2
		exit 2
	}
fi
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
	lock || {
		echo "cannot lock $LOCK" >&2
		exit 1
	}
	if [ -f "$STATE/$port" ]; then
		read -r _ _ old_interface old_owner <"$STATE/$port" 2>/dev/null || {
			old_interface=''
			old_owner=''
		}
		if owner_alive "$old_owner" "$port"; then
			unlock
			echo busy
			exit 0
		fi
		# The state's owner is gone, so no watcher will give the port back: restore it (when
		# the state names its interface) and clear the stale state before lending again.
		if [ -n "$old_interface" ]; then
			if ! give_back "$port" "$old_interface"; then
				unlock
				echo "cannot give back the stale lend of $port" >&2
				exit 1
			fi
		else
			rm -f "$STATE/$port"
		fi
	fi
	if ! put_state "$port" "until $(($(uptime_s) + seconds)) $interface $$"; then
		unlock
		echo "cannot write $STATE/$port" >&2
		exit 1
	fi
	claimed=1
	touched=1
	unlock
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
	interface=$3
	trap '' HUP
	trap 'exit 143' TERM
	trap 'exit 130' INT
	trap watch_cleanup EXIT
	watch "$port" "$interface"
	;;
keep)
	lock || {
		echo "cannot lock $LOCK" >&2
		exit 1
	}
	read -r _ _ interface owner <"$STATE/$port" 2>/dev/null || {
		unlock
		echo "$port is not lent" >&2
		exit 1
	}
	if ! owner_alive "$owner" "$port"; then
		if [ -n "$interface" ]; then
			if ! give_back "$port" "$interface"; then
				unlock
				echo "cannot give back the stale lend of $port" >&2
				exit 1
			fi
		else
			rm -f "$STATE/$port"
		fi
		unlock
		echo "$port is not lent" >&2
		exit 1
	fi
	if ! put_state "$port" "kept 0 $interface $owner"; then
		unlock
		echo "cannot write $STATE/$port" >&2
		exit 1
	fi
	unlock
	echo kept
	;;
end)
	lock || {
		echo "cannot lock $LOCK" >&2
		exit 1
	}
	read -r _ _ interface _ <"$STATE/$port" 2>/dev/null || {
		unlock
		echo ended
		exit 0
	}
	if [ -n "$interface" ]; then
		if ! give_back "$port" "$interface"; then
			unlock
			echo "cannot give back $port" >&2
			exit 1
		fi
	else
		rm -f "$STATE/$port"
	fi
	unlock
	echo ended
	;;
reconcile)
	lock || {
		echo "cannot lock $LOCK" >&2
		exit 1
	}
	for file in "$STATE"/*; do
		[ -f "$file" ] || continue
		case ${file##*/} in .* | lock | *.tmp.*) continue ;; esac
		port=${file##*/}
		name_ok "$port" || continue
		read -r _ _ interface owner <"$file" 2>/dev/null || {
			interface=''
			owner=''
		}
		if owner_alive "$owner" "$port"; then
			continue
		fi
		if [ -n "$interface" ]; then
			give_back "$port" "$interface" ||
				logger -t uniwrt "cannot give back the stale lend of $port"
		else
			rm -f "$file"
		fi
	done
	unlock
	echo reconciled
	;;
*)
	echo "unknown command" >&2
	exit 2
	;;
esac
