// Commands as argv arrays, never shell strings, with a timeout and bounded output. A command's
// stdio never reaches the agent's stdout, which carries the protocol: its output goes to files
// under RUN, read back once it exits. A read-only command whose output is secret enough that it
// must never reach a file (WireGuard's keys, Tailscale's login URL) is read through a pipe
// instead (`read_pipe`), under a watchdog that kills it after a hard timeout.

import * as fs from "fs";
import { mono_ms } from "./util.uc";
import { TIMEOUT, TOO_LARGE, FAILED } from "./proto.uc";

const RUN = "/var/run/uniwrt/run";
const DEFAULT_TIMEOUT_MS = 10000;
const MAX_TIMEOUT_MS = 600000;
const DEFAULT_MAX_OUTPUT = 1048576;
const MAX_OUTPUT = 16777216;

// $1 is the size limit of each output file in 512-byte blocks and $2 the files' path prefix; the
// command follows. A command that writes more gets SIGXFSZ. The shell writes its pid (and `g`
// when setsid put it in a process group of its own) to `$o.pid` before exec'ing, so the agent
// can kill the whole command when its task is cancelled or the agent goes away.
const WRAP = 'ulimit -f "$1" && o=$2 && shift 2 && ' +
	'if command -v setsid >/dev/null 2>&1; then ' +
	'echo "$$ g" >"$o.pid" && exec setsid "$@" </dev/null >"$o.out" 2>"$o.err"; ' +
	'else echo "$$ p" >"$o.pid" && exec "$@" </dev/null >"$o.out" 2>"$o.err"; fi';
const QUIET = 'exec "$@" </dev/null >/dev/null 2>&1';

// $1 seconds; $2 a marker file; $3... the command. A watchdog kills the command after the
// timeout; it creates the marker first, so the parent can tell a timeout from a command that
// finished at the same moment without trusting the watchdog's (possibly zombie) pid. A final
// 0x1e marks output that ended before the watchdog fired (`read_pipe`). Killing the watchdog
// also kills its sleep child, so no timer process outlives the command.
const PIPE_WRAP = 's=$1; f=$2; shift 2; g=; ' +
	'if command -v setsid >/dev/null 2>&1; then setsid "$@" 2>/dev/null & c=$!; g=1; ' +
	'else "$@" 2>/dev/null & c=$!; fi; ' +
	'( sp=; trap \'[ -z "$sp" ] || kill "$sp" 2>/dev/null; exit 0\' 1 2 15; ' +
	'sleep "$s" & sp=$!; wait "$sp"; : >"$f"; ' +
	'if [ -n "$g" ]; then kill -9 -"$c" 2>/dev/null; fi; ' +
	'kill -9 "$c" 2>/dev/null; exit 0) >/dev/null 2>&1 & w=$!; ' +
	'wait "$c"; r=$?; ' +
	'if [ -e "$f" ]; then kill "$w" 2>/dev/null; wait "$w" 2>/dev/null; exit 124; fi; ' +
	'kill "$w" 2>/dev/null; wait "$w" 2>/dev/null; rm -f "$f"; printf "\\036"; exit "$r"';

const SIGKILL = 9;
const SIGXFSZ = 25;
const READ_MARK = chr(30);
const PIPE_CHUNK = 65536;

let seq = 0;

function self_id() {
	return fs.readlink("/proc/self") ?? "0";
}

// A unique path prefix for one command's files in RUN, allocated by the agent process so the
// parent loop can kill the command (by its pid file) when its task is cancelled.
function reserve() {
	return sprintf("%s/%s.t%d", RUN, self_id(), ++seq);
}

// Checks and completes an `exec` request's arguments: returns them, or { err: message }.
function parse(args) {
	let argv = args.argv;
	if (type(argv) != "array" || !length(argv))
		return { err: "argv must be a non-empty array" };
	for (let arg in argv)
		if (type(arg) != "string" || index(arg, "\0") >= 0)
			return { err: "argv must hold strings without NUL bytes" };
	let timeout_ms = args.timeout_ms ?? DEFAULT_TIMEOUT_MS;
	if (type(timeout_ms) != "int" || timeout_ms < 1 || timeout_ms > MAX_TIMEOUT_MS)
		return { err: `timeout_ms must be between 1 and ${MAX_TIMEOUT_MS}` };
	let max_output = args.max_output ?? DEFAULT_MAX_OUTPUT;
	if (type(max_output) != "int" || max_output < 0 || max_output > MAX_OUTPUT)
		return { err: `max_output must be between 0 and ${MAX_OUTPUT}` };
	return { argv: argv, timeout_ms: timeout_ms, max_output: max_output };
}

// Kills the command that wrote base.pid: its process group when setsid gave it one, else the
// process itself. The pid is a checked integer and the signal's arguments are an argv array.
function terminate(base) {
	let info = fs.readfile(base + ".pid");
	if (info == null)
		return;
	let parts = split(trim(info), " ");
	let pid = parts[0];
	if (match(pid, /^[0-9]+$/)) {
		let target = parts[1] == "g" ? "-" + pid : pid;
		system(["kill", "-9", target], 1000);
	}
	fs.unlink(base + ".pid");
}

// Kills a command whose files have prefix `base` (a cancelled task or the agent shutting down).
function kill(base) {
	terminate(base);
	fs.unlink(base + ".out");
	fs.unlink(base + ".err");
}

// Kills every command this agent process started, for shutdown (a disconnected controller must
// not leave a quiet tcpdump or a stuck daemon's CLI behind). Only this process's prefix is
// touched, since another agent on the node has its own pid.
function kill_all() {
	let prefix = self_id() + ".";
	for (let name in fs.lsdir(RUN) ?? []) {
		if (index(name, prefix) != 0)
			continue;
		let path = `${RUN}/${name}`;
		if (match(name, /\.pid$/))
			terminate(substr(path, 0, length(path) - 4));
		else
			fs.unlink(path);
	}
}

// Removes the WAN probe's ping directories left behind by a probe that was killed before its
// normal exit (its PID can no longer be matched to a live process). Only called at startup.
function cleanup_probes() {
	for (let name in fs.lsdir(RUN) ?? []) {
		if (index(name, "probe.") != 0)
			continue;
		let dir = `${RUN}/${name}`;
		let entries = fs.lsdir(dir);
		if (entries != null) {
			for (let file in entries)
				fs.unlink(`${dir}/${file}`);
			fs.rmdir(dir);
		} else {
			fs.unlink(dir);
		}
	}
}

// Runs a parsed request to completion, blocking: returns { ok: { code, signal, stdout,
// stderr } } or { err: [code, msg] }. Under the event loop it runs in a task of its own; `base`
// is the prefix the parent reserved, so it can kill the command if the task is cancelled.
function run(req, base) {
	// The pid keeps names unique across agents and tasks; the sequence, within one.
	base ??= sprintf("%s/%s.%d", RUN, self_id(), ++seq);
	let blocks = int(req.max_output / 512) + 1;
	let cmd = ["/bin/sh", "-c", WRAP, "sh", sprintf("%d", blocks), base];
	for (let arg in req.argv)
		push(cmd, arg);
	let start = mono_ms();
	let rc = system(cmd, req.timeout_ms);
	let elapsed = mono_ms() - start;
	let timed_out = rc == -SIGKILL && elapsed >= req.timeout_ms;
	// A timed-out shell's own children may still be alive in the group it created.
	if (timed_out)
		terminate(base);
	let stdout = fs.readfile(`${base}.out`, req.max_output + 1) ?? "";
	let stderr = fs.readfile(`${base}.err`, req.max_output + 1) ?? "";
	fs.unlink(`${base}.out`);
	fs.unlink(`${base}.err`);
	fs.unlink(`${base}.pid`);
	let name = req.argv[0];
	if (type(rc) != "int")
		return { err: [FAILED, `cannot run ${name}`] };
	if (timed_out)
		return { err: [TIMEOUT, `${name} did not exit within ${req.timeout_ms} ms`] };
	if (rc == -SIGXFSZ || length(stdout) > req.max_output || length(stderr) > req.max_output)
		return { err: [TOO_LARGE, `${name} wrote more than ${req.max_output} bytes`] };
	return { ok: { code: rc >= 0 ? rc : null, signal: rc < 0 ? -rc : null, stdout: stdout, stderr: stderr } };
}

// Runs a command for its exit code only, discarding its output; null when it could not run.
function status(argv, timeout_ms) {
	let cmd = ["/bin/sh", "-c", QUIET, "sh"];
	for (let arg in argv)
		push(cmd, arg);
	let rc = system(cmd, timeout_ms);
	return type(rc) == "int" ? rc : null;
}

// One argument as a POSIX shell word. `fs.popen` takes a command line and no argv array
// (D-036): every argument is quoted as a single word so no value can become shell syntax.
function shell_word(arg) {
	return "'" + replace(arg, "'", "'\\''") + "'";
}

// Runs a read-only argv through a pipe (never a file) with a hard whole-second timeout: the
// watchdog kills the command after `seconds`. Returns null when it timed out, could not start or
// wrote more than `max_bytes`; with `strict` those failures are reported as an error instead,
// so callers never mistake a failed read for an absent tunnel or service. Only constants and the
// agent's own paths are passed.
function read_pipe(argv, seconds, max_bytes, strict) {
	if (seconds < 1)
		return null;
	// A unique marker file tells whether the watchdog fired; it is never read as output.
	let flag = sprintf("%s/%s.p%d", RUN, self_id(), ++seq);
	fs.unlink(flag);
	let line = "/bin/sh -c " + shell_word(PIPE_WRAP) + " sh " + sprintf("%d", int(seconds)) +
		" " + shell_word(flag);
	for (let arg in argv)
		line += " " + shell_word(arg);
	let p = fs.popen(line + " 2>/dev/null", "r");
	if (!p) {
		fs.unlink(flag);
		if (strict)
			die(sprintf("cannot run %s: could not start", argv[0]));
		return null;
	}
	let text = "";
	let overflow = false;
	let chunk = p.read(PIPE_CHUNK);
	while (chunk != null && length(chunk)) {
		if (length(text) + length(chunk) > max_bytes) {
			overflow = true;
			break;
		}
		text += chunk;
		chunk = p.read(PIPE_CHUNK);
	}
	p.close();
	let timed_out = fs.access(flag) == true;
	fs.unlink(flag);
	if (timed_out) {
		if (strict)
			die(sprintf("cannot read %s: did not finish within %d s", argv[0], int(seconds)));
		return null;
	}
	if (overflow) {
		if (strict)
			die(sprintf("cannot read %s: wrote more than %d bytes", argv[0], max_bytes));
		return null;
	}
	if (!length(text) || substr(text, length(text) - 1) != READ_MARK) {
		if (strict)
			die(sprintf("cannot read %s: ended without an answer", argv[0]));
		return null;
	}
	return substr(text, 0, length(text) - 1);
}

export { RUN, parse, run, status, reserve, kill, kill_all, cleanup_probes, read_pipe, terminate };
