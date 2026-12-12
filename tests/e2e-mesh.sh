#!/bin/bash
# E2E: two real chh-hub binaries link over loopback mesh pins and route a
# frame between agents on DIFFERENT hubs.
set -e
cd /home/z/my-project/work_chh/Chhmounh_V1
BIN=./bin
A_DIR=/tmp/mesh-e2e-a; B_DIR=/tmp/mesh-e2e-b
rm -rf $A_DIR $B_DIR; mkdir -p $A_DIR $B_DIR
echo "aaaa0000" > $A_DIR/mesh-id;  echo "mtok-a" > $A_DIR/mesh-token
echo "zzzz1111" > $B_DIR/mesh-id;  echo "mtok-b" > $B_DIR/mesh-token

$BIN/chh-hub --dir $A_DIR --port 0 --mesh-port 0 --token-file <(echo ta) > /tmp/hub-a.log 2>&1 &
A_PID=$!
sleep 0.4
A_MESH=$(grep -o "mesh 0.0.0.0:[0-9]*" /tmp/hub-a.log | head -1 | cut -d: -f2)
echo "hub A mesh-port=$A_MESH"

$BIN/chh-hub --dir $B_DIR --port 0 --mesh-port 0 --token-file <(echo tb) \
  --mesh-peers "127.0.0.1:$A_MESH:mtok-a:aaaa0000" > /tmp/hub-b.log 2>&1 &
B_PID=$!
sleep 0.4

# Wait for the mesh link to come up (B dials A: zzzz > aaaa).
LINKED=0
for i in $(seq 1 40); do
  if grep -q '"linked":true' $B_DIR/mesh.json 2>/dev/null; then LINKED=1; break; fi
  sleep 0.5
done
echo "mesh link: $LINKED (B peers: $(cat $B_DIR/mesh.json 2>/dev/null | head -c 300))"
[ "$LINKED" = "1" ] || { kill $A_PID $B_PID 2>/dev/null; exit 1; }

# Route a frame across: agents on both hubs via python3 ws clients.
B_PORT=$(grep -o '127.0.0.1:[0-9]*' /tmp/hub-b.log | head -1 | cut -d: -f2)
A_PORT=$(grep -o '127.0.0.1:[0-9]*' /tmp/hub-a.log | head -1 | cut -d: -f2)
python3 - "$A_PORT" "$B_PORT" <<'EOF'
import json, socket, base64, sys, time

def ws_connect(port):
    s = socket.create_connection(("127.0.0.1", port))
    key = base64.b64encode(b"0123456789abcdef").decode()
    req = (f"GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\n"
           f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n")
    s.sendall(req.encode())
    buf = b""
    while b"\r\n\r\n" not in buf:
        buf += s.recv(1024)
    return s

def send_text(s, text):
    data = text.encode(); n = len(data)
    mask = b"\x01\x02\x03\x04"
    head = bytearray([0x81])
    if n < 126: head.append(0x80 | n)
    else: head.append(0x80 | 126); head += n.to_bytes(2, "big")
    masked = bytes(b ^ mask[i % 4] for i, b in enumerate(data))
    s.sendall(bytes(head) + mask + masked)

def read_frame(s):
    h = s.recv(2)
    if len(h) < 2: return None
    ln = h[1] & 0x7f
    if ln == 126: ln = int.from_bytes(s.recv(2), "big")
    data = b""
    while len(data) < ln: data += s.recv(ln - len(data))
    return data.decode()

a_port, b_port = int(sys.argv[1]), int(sys.argv[2])

alice = ws_connect(a_port)                      # agent on hub A
send_text(alice, json.dumps({"kind": "login", "name": "alice", "token": "ta"}))
read_frame(alice)
cli = ws_connect(b_port)                        # agent on hub B
send_text(cli, json.dumps({"kind": "login", "name": "cli", "token": "tb"}))
read_frame(cli)
time.sleep(0.3)   # let the announcements land

send_text(cli, json.dumps({"kind": "msg", "to": "alice", "id": "e2e1",
                           "payload": {"t": "note", "text": "hi across the mesh"}}))
got = None
for _ in range(40):
    frame = read_frame(alice)
    if frame and '"send"' in frame:
        got = json.loads(frame); break
assert got, "alice received nothing"
frm = got["from"]
print("alice got:", got["payload"]["text"], "from:", frm)
assert frm.startswith("cli@") and got["payload"]["text"] == "hi across the mesh"

send_text(alice, json.dumps({"kind": "msg", "to": frm, "id": "e2e2",
                             "payload": {"t": "note", "text": "re: alice here"}}))
back = None
for _ in range(40):
    frame = read_frame(cli)
    if frame and '"send"' in frame:
        back = json.loads(frame); break
assert back, "cli received no reply"
print("cli got:  ", back["payload"]["text"], "from:", back["from"])
assert back["from"].startswith("alice@") and back["payload"]["text"] == "re: alice here"
print("E2E-MESH-OK")
EOF
RC=$?
kill $A_PID $B_PID 2>/dev/null
exit $RC
