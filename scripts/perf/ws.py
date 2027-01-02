#!/usr/bin/env python3
"""WebSocket snapshot budget check for scripts/perf.sh ws.

Signs in to the demo, subscribes to the dashboard's main snapshot topics over one WS connection
and prints JSON with the total payload bytes, frame count and milliseconds until all snapshots
arrived. Only the Python standard library is used.
"""
import base64
import http.client
import json
import os
import socket
import ssl
import struct
import sys
import time

TOPICS = ["fleet", "topology", "clients", "dashboard"]
EXPECTED = {
    "fleet_snapshot",
    "topology_snapshot",
    "clients_snapshot",
    "dashboard_snapshot",
}


def fail(message):
    print(f"ws: {message}", file=sys.stderr)
    sys.exit(2)


def login(host, port):
    context = ssl._create_unverified_context()
    conn = http.client.HTTPSConnection(host, port, context=context, timeout=10)
    body = json.dumps({"username": "demo", "password": "demo"})
    conn.request(
        "POST",
        "/api/v1/auth/login",
        body,
        {"content-type": "application/json", "x-uniwrt-csrf": "1"},
    )
    response = conn.getresponse()
    response.read()
    if response.status != 200:
        fail(f"login answered {response.status}")
    cookie = response.getheader("set-cookie")
    conn.close()
    if not cookie:
        fail("login set no session cookie")
    return cookie.split(";", 1)[0]


def read_exact(sock, count):
    data = bytearray()
    while len(data) < count:
        chunk = sock.recv(count - len(data))
        if not chunk:
            raise EOFError("connection closed")
        data.extend(chunk)
    return bytes(data)


def send_text(sock, text):
    payload = text.encode()
    mask = os.urandom(4)
    header = bytearray([0x81])
    length = len(payload)
    if length < 126:
        header.append(0x80 | length)
    elif length < 65536:
        header.append(0x80 | 126)
        header.extend(struct.pack("!H", length))
    else:
        header.append(0x80 | 127)
        header.extend(struct.pack("!Q", length))
    header.extend(mask)
    masked = bytes(byte ^ mask[i % 4] for i, byte in enumerate(payload))
    sock.sendall(header + masked)


def read_message(sock):
    message = bytearray()
    while True:
        first, second = read_exact(sock, 2)
        fin = first & 0x80
        opcode = first & 0x0F
        length = second & 0x7F
        if length == 126:
            length = struct.unpack("!H", read_exact(sock, 2))[0]
        elif length == 127:
            length = struct.unpack("!Q", read_exact(sock, 8))[0]
        mask = read_exact(sock, 4) if second & 0x80 else None
        payload = read_exact(sock, length)
        if mask:
            payload = bytes(byte ^ mask[i % 4] for i, byte in enumerate(payload))
        if opcode == 9:  # ping
            pong = bytearray([0x8A, 0x80 | min(len(payload), 125)])
            pong.extend(os.urandom(4))
            sock.sendall(pong)
            continue
        if opcode == 8:
            raise EOFError("connection closed by the server")
        if opcode in (0, 1, 2):
            message.extend(payload)
            if fin:
                return bytes(message)


def main():
    if len(sys.argv) != 3:
        fail("usage: ws.py <host> <https port>")
    host, port = sys.argv[1], int(sys.argv[2])
    cookie = login(host, port)
    context = ssl._create_unverified_context()
    raw = socket.create_connection((host, port), timeout=10)
    sock = context.wrap_socket(raw, server_hostname=host)
    key = base64.b64encode(os.urandom(16)).decode()
    request = (
        f"GET /api/v1/ws HTTP/1.1\r\n"
        f"Host: {host}:{port}\r\n"
        f"Upgrade: websocket\r\n"
        f"Connection: Upgrade\r\n"
        f"Sec-WebSocket-Key: {key}\r\n"
        f"Sec-WebSocket-Version: 13\r\n"
        f"Origin: https://{host}:{port}\r\n"
        f"Cookie: {cookie}\r\n\r\n"
    )
    sock.sendall(request.encode())
    response = b""
    while b"\r\n\r\n" not in response:
        chunk = sock.recv(4096)
        if not chunk:
            fail("the upgrade closed the connection")
        response += chunk
    status = response.split(b"\r\n", 1)[0]
    if b" 101 " not in status:
        fail(f"the upgrade answered {status!r}")
    started = time.monotonic()
    send_text(sock, json.dumps({"sub": TOPICS}))
    seen = set()
    total = 0
    frames = 0
    deadline = started + 10
    while not EXPECTED.issubset(seen):
        if time.monotonic() > deadline:
            fail(f"timed out waiting for snapshots; saw {sorted(seen)}")
        payload = read_message(sock)
        frames += 1
        try:
            message = json.loads(payload)
        except json.JSONDecodeError:
            continue
        kind = message.get("type")
        if kind == "error":
            fail(f"the server refused the subscription: {message.get('message')}")
        if kind in EXPECTED and kind not in seen:
            seen.add(kind)
            total += len(payload)
    elapsed_ms = (time.monotonic() - started) * 1000.0
    sock.close()
    print(
        json.dumps(
            {
                "bytes": total,
                "ms": round(elapsed_ms, 1),
                "frames": frames,
                "topics": sorted(seen),
            }
        )
    )


if __name__ == "__main__":
    main()
