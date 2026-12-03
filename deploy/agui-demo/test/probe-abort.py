"""中途断连：客户端读到第 5 条就断开，看服务端是否报错/是否还能继续服务。"""
import json
import socket
import urllib.request

HOST, PORT = "127.0.0.1", 8010
PATH = "/agui/run?matterId=PAC-2026-0417"

s = socket.create_connection((HOST, PORT), timeout=10)
s.sendall(f"GET {PATH} HTTP/1.1\r\nHost: {HOST}\r\nAccept: text/event-stream\r\n\r\n".encode())
buf, got = b"", 0
while got < 5:
    chunk = s.recv(2048)
    if not chunk:
        break
    buf += chunk
    got = buf.count(b"data:")
s.close()
print("断连前已收事件数:", got)

# 服务端应仍正常
r = urllib.request.urlopen(f"http://{HOST}:{PORT}/health", timeout=10)
print("断连后 /health:", r.status)

r = urllib.request.urlopen(f"http://{HOST}:{PORT}/agui/run?matterId=PAC-2026-0633", timeout=30)
raw = r.read().decode()
print("断连后新 run 事件数:", len([l for l in raw.splitlines() if l.startswith("data:")]))
