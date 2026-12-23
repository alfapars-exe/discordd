"""What is on the wire between the bot and LiveKit, without decrypting it.
Runs in the LiveKit container's network namespace:

  docker run --rm -d --name <yours> --network container:<livekit> --cap-add NET_RAW \\
    -v <this directory>:/tools:ro -v <out>:/out python:3.12-slim \\
    python -I -u /tools/sniff.py /out/sniff.jsonl <udp-port> <tcp-port> [interface]

(the ports are LiveKit's rtc.udp_port and rtc.tcp_port). Writes JSON lines
until SIGTERM, `t` being the kernel's receive time:
  - DTLS ClientHello / ServerHello: offered / selected use_srtp profiles
    (extension 0x000e), the selected cipher suite;
  - RTP headers, which SRTP leaves in the clear: ssrc, seq, ts, marker,
    payload type, extension ids, `srtp_len`;
  - TCP SYN / SYN-ACK on the ICE-TCP port (RFC 4571 framing inside).
Loopback is left out unless it is the named interface: when the bot shares
the namespace, name `lo` (each packet is then seen twice, and the outgoing
copy is dropped). music-packets.mjs reads the file for the bot's pace.
"""
import json
import signal
import socket
import struct
import sys
import time

UDP_PORT = int(sys.argv[2])
TCP_PORT = int(sys.argv[3])
ONLY = sys.argv[4] if len(sys.argv) > 4 else None
SO_TIMESTAMPNS = 35  # asm-generic/socket.h
PROFILES = {1: "SRTP_AES128_CM_HMAC_SHA1_80", 2: "SRTP_AES128_CM_HMAC_SHA1_32",
            7: "SRTP_AEAD_AES_128_GCM", 8: "SRTP_AEAD_AES_256_GCM"}

out = open(sys.argv[1], "w", buffering=1)
running = True


def stop(*_):
    global running
    running = False


signal.signal(signal.SIGTERM, stop)
signal.signal(signal.SIGINT, stop)


when = 0.0


def emit(**kw):
    kw["t"] = round(when or time.time(), 6)
    out.write(json.dumps(kw) + "\n")


def parse_exts(b):
    exts = {}
    i = 0
    while i + 4 <= len(b):
        typ, ln = struct.unpack("!HH", b[i:i + 4])
        exts[typ] = b[i + 4:i + 4 + ln]
        i += 4 + ln
    return exts


def srtp_list(e):
    n = struct.unpack("!H", e[:2])[0]
    return [PROFILES.get(struct.unpack("!H", e[2 + j:4 + j])[0], hex(struct.unpack("!H", e[2 + j:4 + j])[0]))
            for j in range(0, n, 2)]


def dtls(p, meta):
    i = 0
    while i + 13 <= len(p):
        ctype = p[i]
        epoch = struct.unpack("!H", p[i + 3:i + 5])[0]
        ln = struct.unpack("!H", p[i + 11:i + 13])[0]
        rec = p[i + 13:i + 13 + ln]
        i += 13 + ln
        if ctype != 22 or epoch != 0 or len(rec) < 12:
            continue
        mtype = rec[0]
        mlen = int.from_bytes(rec[1:4], "big")
        foff = int.from_bytes(rec[6:9], "big")
        flen = int.from_bytes(rec[9:12], "big")
        body = rec[12:12 + flen]
        if mtype not in (1, 2) or foff != 0 or flen != mlen:
            if mtype in (1, 2):
                emit(kind="dtls_fragment", msg=mtype, **meta)
            continue
        try:
            j = 2 + 32
            sid = body[j]
            j += 1 + sid
            if mtype == 1:
                ck = body[j]
                j += 1 + ck
                cs = struct.unpack("!H", body[j:j + 2])[0]
                j += 2 + cs
                cm = body[j]
                j += 1 + cm
                el = struct.unpack("!H", body[j:j + 2])[0]
                exts = parse_exts(body[j + 2:j + 2 + el])
                if ck == 0 and 14 not in exts:
                    pass
                emit(kind="dtls_client_hello", cookie_len=ck,
                     use_srtp_offered=srtp_list(exts[14]) if 14 in exts else None, **meta)
            else:
                suite = struct.unpack("!H", body[j:j + 2])[0]
                j += 3
                el = struct.unpack("!H", body[j:j + 2])[0]
                exts = parse_exts(body[j + 2:j + 2 + el])
                emit(kind="dtls_server_hello", cipher_suite=hex(suite),
                     use_srtp_selected=srtp_list(exts[14]) if 14 in exts else None, **meta)
        except Exception as e:  # noqa: BLE001
            emit(kind="dtls_parse_error", err=str(e), **meta)


def rtp(p, meta):
    b1 = p[1]
    if 192 <= b1 <= 223:
        return  # RTCP
    if len(p) < 12:
        return
    x = bool(p[0] & 0x10)
    cc = p[0] & 0x0F
    seq, ts, ssrc = struct.unpack("!HII", p[2:12])
    j = 12 + 4 * cc
    ext_ids = []
    profile = None
    if x and len(p) >= j + 4:
        profile, words = struct.unpack("!HH", p[j:j + 4])
        eb = p[j + 4:j + 4 + 4 * words]
        k = 0
        if profile == 0xBEDE:
            while k < len(eb):
                if eb[k] == 0:
                    k += 1
                    continue
                eid = eb[k] >> 4
                ln = (eb[k] & 0x0F) + 1
                if eid == 15:
                    break
                ext_ids.append(eid)
                k += 1 + ln
        elif profile & 0xFFF0 == 0x1000:
            while k + 1 < len(eb):
                if eb[k] == 0:
                    k += 1
                    continue
                eid, ln = eb[k], eb[k + 1]
                ext_ids.append(eid)
                k += 2 + ln
        j += 4 + 4 * words
    emit(kind="rtp", ssrc=ssrc, seq=seq, ts=ts, m=int(bool(b1 & 0x80)), pt=b1 & 0x7F, x=int(x),
         ext_profile=hex(profile) if profile is not None else None, ext_ids=ext_ids, srtp_len=len(p) - j, **meta)


def classify(p, meta):
    if not p:
        return
    b0 = p[0]
    if 20 <= b0 <= 63:
        dtls(p, meta)
    elif 128 <= b0 <= 191:
        rtp(p, meta)


tcp_buf = {}

s = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.ntohs(0x0003))
s.settimeout(0.5)
s.setsockopt(socket.SOL_SOCKET, SO_TIMESTAMPNS, 1)
s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4 << 20)
emit(kind="start")
while running:
    try:
        frame, anc, _, addr = s.recvmsg(65535, 64)
    except socket.timeout:
        continue
    except InterruptedError:
        continue
    ifname, proto, pkttype = addr[0], addr[1], addr[2]
    if ifname != ONLY if ONLY else ifname == "lo":
        continue
    if ifname == "lo" and pkttype == socket.PACKET_OUTGOING:
        continue
    when = 0.0
    for level, kind, data in anc:
        if level == socket.SOL_SOCKET and kind == SO_TIMESTAMPNS:
            sec, nsec = struct.unpack("qq", data[:16])
            when = sec + nsec / 1e9
    if proto != 0x0800 or len(frame) < 34:
        continue
    ip = frame[14:]
    ihl = (ip[0] & 0x0F) * 4
    iproto = ip[9]
    src = socket.inet_ntoa(ip[12:16])
    dst = socket.inet_ntoa(ip[16:20])
    l4 = ip[ihl:]
    if iproto == 17 and len(l4) >= 8:
        sp, dp = struct.unpack("!HH", l4[:4])
        if UDP_PORT not in (sp, dp):
            continue
        to_sfu = dp == UDP_PORT
        client = f"{src}:{sp}" if to_sfu else f"{dst}:{dp}"
        classify(l4[8:], {"tr": "udp", "dir": "to_sfu" if to_sfu else "from_sfu", "client": client})
    elif iproto == 6 and len(l4) >= 20:
        sp, dp = struct.unpack("!HH", l4[:4])
        if TCP_PORT not in (sp, dp):
            continue
        seqn = struct.unpack("!I", l4[4:8])[0]
        off = (l4[12] >> 4) * 4
        flags = l4[13]
        to_sfu = dp == TCP_PORT
        client = f"{src}:{sp}" if to_sfu else f"{dst}:{dp}"
        key = (src, sp, dst, dp)
        meta = {"tr": "tcp", "dir": "to_sfu" if to_sfu else "from_sfu", "client": client}
        if flags & 0x02:
            emit(kind="tcp_syn" if not flags & 0x10 else "tcp_synack", **meta)
            tcp_buf[key] = [seqn + 1, b""]
            continue
        data = l4[off:]
        if not data or key not in tcp_buf:
            continue
        exp, buf = tcp_buf[key]
        if seqn != exp:
            continue  # retransmission or out of order: skip (loopback)
        buf += data
        exp += len(data)
        while len(buf) >= 2:
            n = struct.unpack("!H", buf[:2])[0]
            if len(buf) < 2 + n:
                break
            classify(buf[2:2 + n], meta)
            buf = buf[2 + n:]
        tcp_buf[key] = [exp, buf]
emit(kind="stop")
out.close()
