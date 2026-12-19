"""Private FastCGI client for native application checks and fixtures."""
import socket
import struct


def record(kind, payload=b""):
    padding = -len(payload) % 8
    return struct.pack(">BBHHBB", 1, kind, 27, len(payload), padding, 0) + payload + bytes(padding)


def stream(kind, data, width):
    return b"".join(record(kind, data[i:i+width]) for i in range(0, len(data), width)) + record(kind)


def fieldsize(text):
    return bytes([len(text)]) if len(text) < 128 else struct.pack(">I", 0x80000000 + len(text))


def encode(fields, body):
    # Exercise both length encodings, split parameter fields, payloads and padding.
    fields += [("HTTP_USER_AGENT", "x" * 182)]
    pairs = [(name.encode(), value.encode()) for name, value in fields]
    params = b"".join(fieldsize(k) + fieldsize(v) + k + v for k, v in pairs)
    return record(1, struct.pack(">HB5x", 1, 0)) + stream(4, params, 23) + stream(5, body, 16384)


def connect(root, name="web.sock", timeout=10):
    peer = socket.socket(socket.AF_UNIX)
    peer.settimeout(timeout)
    peer.connect(str(root / name))
    return peer


def exchange(root, name, fields, body, timeout=10):
    with connect(root, name, timeout) as peer:
        peer.sendall(encode(fields, body))
        parts = []
        with peer.makefile("rb") as file:
            while True:
                version, kind, ident, n, pad, _ = struct.unpack(">BBHHBB", file.read(8))
                if version != 1 or ident != 27:
                    raise ValueError("invalid FastCGI response")
                data = file.read(n)
                if len(data) != n or len(file.read(pad)) != pad:
                    raise ValueError("incomplete FastCGI response")
                if kind == 3:
                    if data != bytes(8) or not parts or parts[-1] != b"":
                        raise ValueError("incomplete FastCGI exchange")
                    break
                if kind != 6:
                    raise ValueError("unexpected FastCGI record")
                parts.append(data)
    head, body = b"".join(parts).split(b"\r\n\r\n", 1)
    headers = dict(row.split(": ", 1) for row in head.decode().split("\r\n"))
    return headers, body
