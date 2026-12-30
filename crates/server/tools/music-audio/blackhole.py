"""Adds blackhole routes 0.0.0.0/1 and 128.0.0.0/1 in the current network namespace
(rtnetlink, no iproute2 needed). Run in a sidecar sharing the LiveKit container's netns
with NET_ADMIN. Destinations on the container's own subnet (the Docker gateway that
proxies the published TCP ports) keep their more specific connected route, so published
TCP keeps working; everything else (LiveKit's UDP towards the host's interface addresses,
which made the unpublished UDP port irrelevant) is dropped. Prints the routing table after.
"""
import socket
import struct

NETLINK_ROUTE = 0
RTM_NEWROUTE, RTM_GETROUTE = 24, 26
NLM_F_REQUEST, NLM_F_ACK, NLM_F_EXCL, NLM_F_CREATE, NLM_F_DUMP = 1, 4, 0x200, 0x400, 0x300
RTN_BLACKHOLE, RTA_DST, RT_TABLE_MAIN = 6, 1, 254

s = socket.socket(socket.AF_NETLINK, socket.SOCK_RAW, NETLINK_ROUTE)
s.bind((0, 0))
seq = 1
for net in ("0.0.0.0", "128.0.0.0"):
    rtmsg = struct.pack("BBBBBBBBI", socket.AF_INET, 1, 0, 0, RT_TABLE_MAIN, 3, 0, RTN_BLACKHOLE, 0)
    attr = struct.pack("HH", 8, RTA_DST) + socket.inet_aton(net)
    body = rtmsg + attr
    hdr = struct.pack("IHHII", 16 + len(body), RTM_NEWROUTE, NLM_F_REQUEST | NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL, seq, 0)
    s.send(hdr + body)
    resp = s.recv(65535)
    err = struct.unpack("i", resp[16:20])[0]
    print(f"blackhole {net}/1: {'ok' if err == 0 else 'error ' + str(err)}")
    seq += 1

# dump IPv4 routes
s.send(struct.pack("IHHII", 16 + 12, RTM_GETROUTE, NLM_F_REQUEST | NLM_F_DUMP, seq, 0)
       + struct.pack("BBBBBBBBI", socket.AF_INET, 0, 0, 0, 0, 0, 0, 0, 0))
done = False
while not done:
    data = s.recv(65535)
    i = 0
    while i < len(data):
        ln, typ = struct.unpack("IH", data[i:i + 6])
        if typ == 3:  # NLMSG_DONE
            done = True
            break
        fam, dlen, slen, tos, table, proto, scope, rtype, flags = struct.unpack("BBBBBBBBI", data[i + 16:i + 28])
        j = i + 28
        dst, gw, oif = "0.0.0.0", None, None
        while j < i + ln:
            alen, atyp = struct.unpack("HH", data[j:j + 4])
            val = data[j + 4:j + alen]
            if atyp == 1:
                dst = socket.inet_ntoa(val)
            elif atyp == 5:
                gw = socket.inet_ntoa(val)
            elif atyp == 4:
                oif = struct.unpack("I", val)[0]
            j += (alen + 3) & ~3
        if table == RT_TABLE_MAIN:
            print(f"route {dst}/{dlen} type={rtype} gw={gw} oif={oif}")
        i += (ln + 3) & ~3
