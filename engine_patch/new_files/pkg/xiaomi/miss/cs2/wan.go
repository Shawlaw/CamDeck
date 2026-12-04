package cs2

import (
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"net"
	"strconv"
	"strings"
	"syscall"
	"time"
)

// Options configures a CS2 connection with optional WAN P2P / cloud relay fallback.
type Options struct {
	Host       string // LAN IP (or host:port)
	Transport  string // "", "udp", "tcp", "lan", "wan", "p2p", "relay"
	UID        string // CS2 p2p_id, e.g. "XMCNAO-123456-ABCDE"
	InitString string // CS2 encoded directory server list
	CRCKey     string // optional CS2 packet obfuscation key
}

const (
	dirPort = 32100

	msgHello            = 0x00
	msgHelloAck         = 0x01
	msgP2PReq           = 0x20
	msgP2PReqAck        = 0x21
	msgSessionInfo      = 0x28
	msgPunchTo          = 0x40
	msgListReq1         = 0x67
	msgListReq          = 0x68
	msgListReqAck       = 0x69
	msgRlyHello         = 0x70
	msgRlyHelloAck      = 0x71
	msgRlyPort          = 0x72
	msgRlyPortAck       = 0x73
	msgRlyByteCount     = 0x78
	msgRlyReq           = 0x80
	msgRlyReqAck        = 0x81
	msgRlyTo            = 0x82
	msgRlyPkt           = 0x83
	msgRlyRdy           = 0x84
	msgReportSessionRdy = 0xF9
)

var initStringShuffle = [54]byte{
	0x49, 0x59, 0x43, 0x3d, 0xb5, 0xbf, 0x6d, 0xa3, 0x47, 0x53,
	0x4f, 0x61, 0x65, 0xe3, 0x71, 0xe9, 0x67, 0x7f, 0x02, 0x03,
	0x0b, 0xad, 0xb3, 0x89, 0x2b, 0x2f, 0x35, 0xc1, 0x6b, 0x8b,
	0x95, 0x97, 0x11, 0xe5, 0xa7, 0x0d, 0xef, 0xf1, 0x05, 0x07,
	0x83, 0xfb, 0x9d, 0x3b, 0xc5, 0xc7, 0x13, 0x17, 0x1d, 0x1f,
	0x25, 0x29, 0xd3, 0xdf,
}

var propCipherTable = [256]byte{
	0x7C, 0x9C, 0xE8, 0x4A, 0x13, 0xDE, 0xDC, 0xB2, 0x2F, 0x21, 0x23, 0xE4, 0x30, 0x7B, 0x3D, 0x8C,
	0xBC, 0x0B, 0x27, 0x0C, 0x3C, 0xF7, 0x9A, 0xE7, 0x08, 0x71, 0x96, 0x00, 0x97, 0x85, 0xEF, 0xC1,
	0x1F, 0xC4, 0xDB, 0xA1, 0xC2, 0xEB, 0xD9, 0x01, 0xFA, 0xBA, 0x3B, 0x05, 0xB8, 0x15, 0x87, 0x83,
	0x28, 0x72, 0xD1, 0x8B, 0x5A, 0xD6, 0xDA, 0x93, 0x58, 0xFE, 0xAA, 0xCC, 0x6E, 0x1B, 0xF0, 0xA3,
	0x88, 0xAB, 0x43, 0xC0, 0x0D, 0xB5, 0x45, 0x38, 0x4F, 0x50, 0x22, 0x66, 0x20, 0x7F, 0x07, 0x5B,
	0x14, 0x98, 0x1D, 0x9B, 0xA7, 0x2A, 0xB9, 0xA8, 0xCB, 0xF1, 0xFC, 0x49, 0x47, 0x06, 0x3E, 0xB1,
	0x0E, 0x04, 0x3A, 0x94, 0x5E, 0xEE, 0x54, 0x11, 0x34, 0xDD, 0x4D, 0xF9, 0xEC, 0xC7, 0xC9, 0xE3,
	0x78, 0x1A, 0x6F, 0x70, 0x6B, 0xA4, 0xBD, 0xA9, 0x5D, 0xD5, 0xF8, 0xE5, 0xBB, 0x26, 0xAF, 0x42,
	0x37, 0xD8, 0xE1, 0x02, 0x0A, 0xAE, 0x5F, 0x1C, 0xC5, 0x73, 0x09, 0x4E, 0x69, 0x24, 0x90, 0x6D,
	0x12, 0xB3, 0x19, 0xAD, 0x74, 0x8A, 0x29, 0x40, 0xF5, 0x2D, 0xBE, 0xA5, 0x59, 0xE0, 0xF4, 0x79,
	0xD2, 0x4B, 0xCE, 0x89, 0x82, 0x48, 0x84, 0x25, 0xC6, 0x91, 0x2B, 0xA2, 0xFB, 0x8F, 0xE9, 0xA6,
	0xB0, 0x9E, 0x3F, 0x65, 0xF6, 0x03, 0x31, 0x2E, 0xAC, 0x0F, 0x95, 0x2C, 0x5C, 0xED, 0x39, 0xB7,
	0x33, 0x6C, 0x56, 0x7E, 0xB4, 0xA0, 0xFD, 0x7A, 0x81, 0x53, 0x51, 0x86, 0x8D, 0x9F, 0x77, 0xFF,
	0x6A, 0x80, 0xDF, 0xE2, 0xBF, 0x10, 0xD7, 0x75, 0x64, 0x57, 0x76, 0xF3, 0x55, 0xCD, 0xD0, 0xC8,
	0x18, 0xE6, 0x36, 0x41, 0x62, 0xCF, 0x99, 0xF2, 0x32, 0x4C, 0x67, 0x60, 0x61, 0x92, 0xCA, 0xD3,
	0xEA, 0x63, 0x7D, 0x16, 0xB6, 0x8E, 0xD4, 0x68, 0x35, 0xC3, 0x52, 0x9D, 0x46, 0x44, 0x1E, 0x17,
}

// DecodeInitString decodes a CS2/PPPP InitString (e.g. "EBGAEKBK..." or "EBGA...:KEY")
// into directory server IPs/hosts and an optional trailing key.
func DecodeInitString(encoded string) ([]string, string) {
	s := strings.TrimSpace(encoded)
	if s == "" {
		return nil, ""
	}
	var key string
	if idx := strings.IndexByte(s, ':'); idx >= 0 {
		key = s[idx+1:]
		s = s[:idx]
	}
	s = strings.ToUpper(strings.TrimSpace(s))
	if len(s) < 2 || len(s)%2 != 0 {
		return nil, key
	}

	n := len(s) / 2
	out := make([]byte, n)
	for q := 0; q < n; q++ {
		hi := s[q*2]
		lo := s[q*2+1]
		if hi < 'A' || hi > 'P' || lo < 'A' || lo > 'P' {
			return nil, key
		}
		x := byte(0x39) ^ initStringShuffle[q%len(initStringShuffle)]
		for p := 0; p < q; p++ {
			x ^= out[p]
		}
		out[q] = x ^ ((lo - 'A') + ((hi - 'A') << 4))
	}

	var servers []string
	seen := make(map[string]struct{}, 4)
	for _, part := range strings.Split(string(out), ",") {
		part = strings.TrimSpace(part)
		if part == "" {
			continue
		}
		if _, dup := seen[part]; dup {
			continue
		}
		seen[part] = struct{}{}
		servers = append(servers, part)
	}
	return servers, key
}

func propHash(key string) [4]byte {
	var k [4]byte
	limit := len(key)
	if limit > 20 {
		limit = 20
	}
	for i := 0; i < limit; i++ {
		b := key[i]
		k[0] += b
		k[1] -= b
		k[2] += b / 3
		k[3] ^= b
	}
	return k
}

func propEncrypt(key string, src []byte) []byte {
	if key == "" || len(src) == 0 {
		return src
	}
	k := propHash(key)
	out := make([]byte, len(src))
	out[0] = propCipherTable[k[0]] ^ src[0]
	for i := 1; i < len(src); i++ {
		prev := out[i-1]
		out[i] = propCipherTable[k[prev&3]+prev] ^ src[i]
	}
	return out
}

func propDecrypt(key string, src []byte) []byte {
	if key == "" || len(src) == 0 {
		return src
	}
	k := propHash(key)
	out := make([]byte, len(src))
	out[0] = propCipherTable[k[0]] ^ src[0]
	for i := 1; i < len(src); i++ {
		prev := src[i-1]
		out[i] = propCipherTable[k[prev&3]+prev] ^ src[i]
	}
	return out
}

func packUID(did string) ([]byte, error) {
	parts := strings.Split(strings.TrimSpace(did), "-")
	if len(parts) != 3 || parts[0] == "" || parts[2] == "" {
		return nil, fmt.Errorf("cs2: invalid p2p_id %q", did)
	}
	serial, err := strconv.ParseUint(parts[1], 10, 32)
	if err != nil {
		return nil, fmt.Errorf("cs2: invalid p2p_id serial %q: %w", did, err)
	}
	b := make([]byte, 20)
	copy(b[0:8], parts[0])
	binary.BigEndian.PutUint32(b[8:12], uint32(serial))
	copy(b[12:20], parts[2])
	return b, nil
}

func packSockaddr(ip net.IP, port uint16) []byte {
	b := make([]byte, 16)
	binary.BigEndian.PutUint16(b[0:2], 2) // AF_INET big-endian (CS2 quirk)
	binary.LittleEndian.PutUint16(b[2:4], port)
	if ip4 := ip.To4(); ip4 != nil {
		b[4], b[5], b[6], b[7] = ip4[3], ip4[2], ip4[1], ip4[0]
	}
	return b
}

func parseSockaddr(b []byte) (net.IP, uint16, bool) {
	if len(b) < 8 {
		return nil, 0, false
	}
	port := binary.LittleEndian.Uint16(b[2:4])
	ip := net.IPv4(b[7], b[6], b[5], b[4]).To4()
	if ip == nil || ip.Equal(net.IPv4zero) || port == 0 {
		return nil, 0, false
	}
	return ip, port, true
}

func buildFrame(msgType byte, body []byte) []byte {
	out := make([]byte, 4+len(body))
	out[0] = magic
	out[1] = msgType
	binary.BigEndian.PutUint16(out[2:4], uint16(len(body)))
	copy(out[4:], body)
	return out
}

type ipPort struct {
	ip   string
	port uint16
}

func isRouteUnreachable(err error) bool {
	if err == nil {
		return false
	}
	if errors.Is(err, syscall.ENETUNREACH) || errors.Is(err, syscall.EHOSTUNREACH) || errors.Is(err, syscall.EAFNOSUPPORT) {
		return true
	}
	msg := strings.ToLower(err.Error())
	return strings.Contains(msg, "unreachable") || strings.Contains(msg, "no route to host")
}

// handshakeLANFast probes the local IP with a tight deadline when WAN fallback is available,
// aborting immediately if the OS reports no route (e.g. cellular 4G/5G without home LAN).
func handshakeLANFast(host, transport string, probeTimeout time.Duration) (net.Conn, error) {
	conn, err := newUDPConn(host, 32108)
	if err != nil {
		return nil, err
	}
	uc := conn.(*udpConn)

	req := []byte{magic, msgLanSearch, 0, 0}
	if _, err := uc.Write(req); err != nil {
		_ = uc.Close()
		return nil, err
	}

	deadline := time.Now().Add(probeTimeout)
	_ = uc.SetReadDeadline(deadline)

	// Re-send once mid-probe in case a single Wi-Fi UDP frame drops.
	resendAt := time.Now().Add(180 * time.Millisecond)
	resent := false

	buf := make([]byte, 1200)
	var punchRes []byte
	for time.Now().Before(deadline) {
		if !resent && time.Now().After(resendAt) {
			resent = true
			if _, werr := uc.Write(req); werr != nil && isRouteUnreachable(werr) {
				_ = uc.Close()
				return nil, werr
			}
		}
		step := time.Until(deadline)
		if !resent && time.Until(resendAt) < step {
			step = time.Until(resendAt)
		}
		if step < 10*time.Millisecond {
			step = 10 * time.Millisecond
		}
		_ = uc.SetReadDeadline(time.Now().Add(step))
		n, addr, rerr := uc.UDPConn.ReadFromUDP(buf)
		if rerr != nil {
			if ne, ok := rerr.(net.Error); ok && ne.Timeout() {
				continue
			}
			_ = uc.Close()
			return nil, rerr
		}
		if !addr.IP.Equal(uc.addr.IP) || n < 16 {
			continue
		}
		if buf[0] == magic && buf[1] == msgPunchPkt {
			uc.addr.Port = addr.Port
			punchRes = append([]byte(nil), buf[:n]...)
			break
		}
	}

	if punchRes == nil {
		_ = uc.Close()
		return nil, fmt.Errorf("cs2: lan probe timeout (%s)", host)
	}

	// LAN camera responded! Complete the standard LAN handshake with normal 3s budget.
	_ = uc.SetDeadline(time.Now().Add(3 * time.Second))

	var msgUDP, msgTCP byte
	if transport == "" || transport == "udp" || transport == "lan" {
		msgUDP = msgP2PRdyUDP
	}
	if transport == "" || transport == "tcp" || transport == "lan" {
		msgTCP = msgP2PRdyTCP
	}

	res, err := uc.WriteUntil(punchRes, func(res []byte) bool {
		return res[1] == msgUDP || res[1] == msgTCP
	})
	if err != nil {
		_ = uc.Close()
		return nil, err
	}

	_ = uc.SetDeadline(time.Time{})

	if res[1] == msgTCP {
		_ = uc.Close()
		return newTCPConn(uc.RemoteAddr().String())
	}

	return uc, nil
}

// wanUDPSocket manages a UDP socket for CS2 WAN handshakes, with automatic IPv6 NAT64 fallback
// for IPv6-only cellular carriers (RFC 6146).
type wanUDPSocket struct {
	pc       *net.UDPConn
	useNAT64 bool
	v6Cache  map[string]net.IP
}

func openWANUDPSocket(firstServer string) (*wanUDPSocket, error) {
	pc4, err := net.ListenUDP("udp4", nil)
	if err == nil {
		return &wanUDPSocket{pc: pc4}, nil
	}
	// Fallback to IPv6 socket for pure-IPv6 NAT64 cellular networks.
	pc6, err6 := net.ListenUDP("udp6", nil)
	if err6 != nil {
		return nil, err
	}
	return &wanUDPSocket{pc: pc6, useNAT64: true, v6Cache: make(map[string]net.IP)}, nil
}

func (s *wanUDPSocket) switchToNAT64() error {
	if s.useNAT64 {
		return errors.New("already in NAT64 mode")
	}
	pc6, err := net.ListenUDP("udp6", nil)
	if err != nil {
		return err
	}
	_ = s.pc.Close()
	s.pc = pc6
	s.useNAT64 = true
	s.v6Cache = make(map[string]net.IP)
	return nil
}

func (s *wanUDPSocket) resolveAddr(ipStr string, port uint16) *net.UDPAddr {
	if !s.useNAT64 {
		ip := net.ParseIP(ipStr)
		if ip == nil {
			if addrs, err := net.LookupIP(ipStr); err == nil {
				for _, a := range addrs {
					if a4 := a.To4(); a4 != nil {
						ip = a4
						break
					}
				}
			}
		} else {
			ip = ip.To4()
		}
		if ip == nil {
			return nil
		}
		return &net.UDPAddr{IP: ip, Port: int(port)}
	}
	if cached, ok := s.v6Cache[ipStr]; ok {
		return &net.UDPAddr{IP: cached, Port: int(port)}
	}
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	if ips, err := net.DefaultResolver.LookupIP(ctx, "ip6", ipStr); err == nil && len(ips) > 0 {
		s.v6Cache[ipStr] = ips[0]
		return &net.UDPAddr{IP: ips[0], Port: int(port)}
	}
	// Standard RFC 6052 well-known NAT64 prefix fallback: 64:ff9b::/96
	if ip4 := net.ParseIP(ipStr).To4(); ip4 != nil {
		v6 := net.IP{0x00, 0x64, 0xff, 0x9b, 0, 0, 0, 0, 0, 0, 0, 0, ip4[0], ip4[1], ip4[2], ip4[3]}
		s.v6Cache[ipStr] = v6
		return &net.UDPAddr{IP: v6, Port: int(port)}
	}
	return nil
}

func (s *wanUDPSocket) sendTo(ipStr string, port uint16, pkt []byte) error {
	addr := s.resolveAddr(ipStr, port)
	if addr == nil {
		return fmt.Errorf("cs2: cannot resolve %s:%d", ipStr, port)
	}
	_, err := s.pc.WriteToUDP(pkt, addr)
	return err
}

func (s *wanUDPSocket) addrMatchesIP(addr *net.UDPAddr, ipStr string) bool {
	if addr == nil {
		return false
	}
	if target := s.resolveAddr(ipStr, 1); target != nil {
		return addr.IP.Equal(target.IP)
	}
	return false
}

func (s *wanUDPSocket) Close() error {
	return s.pc.Close()
}

// handshakeWAN connects to a Xiaomi CS2 camera over the public internet using the
// official CS2 PPPP protocol: directory HELLO -> parallel direct UDP hole-punch
// (P2P_REQ/PUNCH_TO/PUNCH_PKT/P2P_RDY) + Xiaomi cloud UDP relay fallback
// (LIST_REQ1/RLY_PORT/RLY_REQ/RLY_PKT/RLY_RDY).
func handshakeWAN(opts Options) (net.Conn, string, error) {
	servers, initKey := DecodeInitString(opts.InitString)
	if len(servers) == 0 {
		return nil, "", errors.New("cs2: missing or invalid init_string for WAN")
	}
	uidBytes, err := packUID(opts.UID)
	if err != nil {
		return nil, "", err
	}

	return handshakeWANWithServers(servers, uidBytes, initKey, opts.CRCKey, opts.Transport, dirPort)
}

func handshakeWANWithServers(
	servers []string,
	uidBytes []byte,
	initKey, crcKey, transport string,
	directoryPort uint16,
) (net.Conn, string, error) {
	sock, err := openWANUDPSocket(servers[0])
	if err != nil {
		return nil, "", fmt.Errorf("cs2: wan udp open: %w", err)
	}
	keepOpen := false
	defer func() {
		if !keepOpen {
			_ = sock.Close()
		}
	}()

	encKey := initKey
	if encKey == "" {
		encKey = crcKey
	}
	activeKey := ""

	sendFramed := func(ipStr string, port uint16, msgType byte, body []byte, key string) error {
		pkt := buildFrame(msgType, body)
		if key != "" {
			pkt = propEncrypt(key, pkt)
		}
		return sock.sendTo(ipStr, port, pkt)
	}

	decodePkt := func(raw []byte) ([]byte, bool) {
		if len(raw) >= 4 && raw[0] == magic {
			return raw, true
		}
		if activeKey != "" && len(raw) >= 4 {
			dec := propDecrypt(activeKey, raw)
			if dec[0] == magic {
				return dec, true
			}
		}
		if encKey != "" && encKey != activeKey && len(raw) >= 4 {
			dec := propDecrypt(encKey, raw)
			if dec[0] == magic {
				activeKey = encKey
				return dec, true
			}
		}
		return nil, false
	}

	isDirAddr := func(addr *net.UDPAddr) bool {
		if addr == nil || addr.Port != int(directoryPort) {
			return false
		}
		for _, srv := range servers {
			if sock.addrMatchesIP(addr, srv) {
				return true
			}
		}
		return false
	}

	// --- Phase 1: HELLO -> HELLO_ACK (discover WAN IP:port & verify reachability) ---
	sendHelloAll := func(key string) int {
		unreach := 0
		for _, srv := range servers {
			if serr := sendFramed(srv, directoryPort, msgHello, nil, key); isRouteUnreachable(serr) {
				unreach++
			}
		}
		return unreach
	}

	if sendHelloAll("") == len(servers) && !sock.useNAT64 {
		// Pure-IPv6 NAT64 cellular carrier detected! Switch socket to udp6 + NAT64.
		if sock.switchToNAT64() == nil {
			sendHelloAll("")
		}
	}

	var wanIP net.IP
	var wanPort uint16
	buf := make([]byte, 1500)
	helloDeadline := time.Now().Add(1800 * time.Millisecond)
	nextRetry := time.Now().Add(400 * time.Millisecond)
	triedEncHello := false

	for time.Now().Before(helloDeadline) {
		if time.Now().After(nextRetry) {
			sendHelloAll("")
			if !triedEncHello && encKey != "" {
				triedEncHello = true
				sendHelloAll(encKey)
			}
			nextRetry = time.Now().Add(450 * time.Millisecond)
		}
		_ = sock.pc.SetReadDeadline(time.Now().Add(200 * time.Millisecond))
		n, _, rerr := sock.pc.ReadFromUDP(buf)
		if rerr != nil {
			if ne, ok := rerr.(net.Error); ok && ne.Timeout() {
				continue
			}
			return nil, "", fmt.Errorf("cs2: wan hello read: %w", rerr)
		}
		pkt, ok := decodePkt(buf[:n])
		if !ok || pkt[1] != msgHelloAck || len(pkt) < 20 {
			continue
		}
		if ip, port, valid := parseSockaddr(pkt[4:20]); valid {
			wanIP, wanPort = ip, port
			break
		}
	}

	if wanIP == nil {
		return nil, "", errors.New("cs2: wan directory HELLO timeout")
	}

	// --- Phase 2: Parallel P2P_REQ (direct UDP hole-punch) + LIST_REQ1 (cloud relay list) ---
	wantDirect := transport != "relay"
	wantRelay := transport != "p2p"

	p2pBody := make([]byte, 36)
	copy(p2pBody[0:20], uidBytes)
	copy(p2pBody[20:36], packSockaddr(wanIP, wanPort))

	sendPhase2 := func() {
		for _, srv := range servers {
			if wantDirect {
				_ = sendFramed(srv, directoryPort, msgP2PReq, p2pBody, activeKey)
			}
			if wantRelay {
				_ = sendFramed(srv, directoryPort, msgListReq1, uidBytes, activeKey)
			}
		}
	}
	sendPhase2()

	var punchTargets []ipPort
	punchSeen := make(map[ipPort]struct{})
	var relays []ipPort
	relaySeen := make(map[ipPort]struct{})

	addRelay := func(ip net.IP, port uint16) {
		ep := ipPort{ip: ip.String(), port: port}
		if _, exists := relaySeen[ep]; !exists {
			relaySeen[ep] = struct{}{}
			relays = append(relays, ep)
		}
	}

	sendPunchBurst := func() {
		for _, tgt := range punchTargets {
			_ = sendFramed(tgt.ip, tgt.port, msgPunchPkt, uidBytes, activeKey)
			// Mild port-delta sweep on public WAN IPs helps traverse port-incrementing NATs.
			if parsed := net.ParseIP(tgt.ip); parsed != nil && !parsed.IsPrivate() {
				for _, delta := range []int{-1, 1, 2} {
					p := int(tgt.port) + delta
					if p >= 1 && p <= 65535 {
						_ = sendFramed(tgt.ip, uint16(p), msgPunchPkt, uidBytes, activeKey)
					}
				}
			}
		}
	}

	finishDirect := func(from *net.UDPAddr) (net.Conn, string, error) {
		rdy := buildFrame(msgP2PRdyUDP, uidBytes)
		if activeKey != "" {
			rdy = propEncrypt(activeKey, rdy)
		}
		_, _ = sock.pc.WriteToUDP(rdy, from)
		_, _ = sock.pc.WriteToUDP([]byte{magic, msgPing, 0, 0}, from)
		_ = sock.pc.SetDeadline(time.Time{})
		keepOpen = true
		return &udpConn{UDPConn: sock.pc, addr: from, strictAddr: true}, "p2p", nil
	}

	p2pWindow := 900 * time.Millisecond
	if transport == "p2p" {
		p2pWindow = 5 * time.Second
	} else if !wantDirect {
		p2pWindow = 1500 * time.Millisecond
	}
	p2pDeadline := time.Now().Add(p2pWindow)
	nextPunch := time.Now().Add(220 * time.Millisecond)

	for time.Now().Before(p2pDeadline) {
		if !wantDirect && len(relays) > 0 {
			break
		}
		if wantDirect && len(punchTargets) > 0 && time.Now().After(nextPunch) {
			sendPunchBurst()
			nextPunch = time.Now().Add(220 * time.Millisecond)
		}
		_ = sock.pc.SetReadDeadline(time.Now().Add(180 * time.Millisecond))
		n, from, rerr := sock.pc.ReadFromUDP(buf)
		if rerr != nil {
			if ne, ok := rerr.(net.Error); ok && ne.Timeout() {
				continue
			}
			return nil, "", fmt.Errorf("cs2: wan p2p read: %w", rerr)
		}
		pkt, ok := decodePkt(buf[:n])
		if !ok {
			continue
		}
		switch pkt[1] {
		case msgPunchTo:
			if wantDirect && len(pkt) >= 20 {
				if ip, port, valid := parseSockaddr(pkt[4:20]); valid {
					ep := ipPort{ip: ip.String(), port: port}
					if _, exists := punchSeen[ep]; !exists {
						punchSeen[ep] = struct{}{}
						punchTargets = append(punchTargets, ep)
					}
					sendPunchBurst()
				}
			}
		case msgListReqAck:
			if len(pkt) >= 8 {
				cnt := int(pkt[4])
				for i := 0; i < cnt && 8+(i+1)*16 <= len(pkt); i++ {
					if rip, rport, valid := parseSockaddr(pkt[8+i*16 : 8+(i+1)*16]); valid {
						addRelay(rip, rport)
					}
				}
			}
		case msgRlyTo:
			if len(pkt) >= 20 {
				if rip, rport, valid := parseSockaddr(pkt[4:20]); valid {
					addRelay(rip, rport)
				}
			}
		case msgPunchPkt:
			if wantDirect && !isDirAddr(from) {
				// Camera reached us directly! Echo PunchPkt + P2PRdyUDP.
				p := buildFrame(msgPunchPkt, uidBytes)
				r := buildFrame(msgP2PRdyUDP, uidBytes)
				if activeKey != "" {
					p = propEncrypt(activeKey, p)
					r = propEncrypt(activeKey, r)
				}
				_, _ = sock.pc.WriteToUDP(p, from)
				_, _ = sock.pc.WriteToUDP(r, from)
			}
		case msgP2PRdyUDP:
			if wantDirect && !isDirAddr(from) {
				return finishDirect(from)
			}
		}
	}

	if !wantRelay {
		return nil, "", errors.New("cs2: wan direct p2p timeout")
	}

	// --- Phase 3: Xiaomi Cloud UDP Relay (works through CGNAT / Symmetric NAT / 4G / 5G) ---
	if len(relays) == 0 {
		for _, srv := range servers {
			_ = sendFramed(srv, directoryPort, msgListReq1, uidBytes, activeKey)
		}
		listDeadline := time.Now().Add(1200 * time.Millisecond)
		for time.Now().Before(listDeadline) && len(relays) == 0 {
			_ = sock.pc.SetReadDeadline(time.Now().Add(200 * time.Millisecond))
			n, from, rerr := sock.pc.ReadFromUDP(buf)
			if rerr != nil {
				if ne, ok := rerr.(net.Error); ok && ne.Timeout() {
					continue
				}
				break
			}
			pkt, ok := decodePkt(buf[:n])
			if !ok {
				continue
			}
			if pkt[1] == msgP2PRdyUDP && wantDirect && !isDirAddr(from) {
				return finishDirect(from)
			}
			if pkt[1] == msgListReqAck && len(pkt) >= 8 {
				cnt := int(pkt[4])
				for i := 0; i < cnt && 8+(i+1)*16 <= len(pkt); i++ {
					if rip, rport, valid := parseSockaddr(pkt[8+i*16 : 8+(i+1)*16]); valid {
						addRelay(rip, rport)
					}
				}
			} else if pkt[1] == msgRlyTo && len(pkt) >= 20 {
				if rip, rport, valid := parseSockaddr(pkt[4:20]); valid {
					addRelay(rip, rport)
				}
			}
		}
	}

	if len(relays) == 0 {
		return nil, "", errors.New("cs2: no cloud relay servers returned")
	}

	maxRelays := 3
	if len(relays) < maxRelays {
		maxRelays = len(relays)
	}

	for rIdx := 0; rIdx < maxRelays; rIdx++ {
		rel := relays[rIdx]

		// 3a. Allocate a relay session port + 4-byte magic token via RLY_PORT.
		_ = sendFramed(rel.ip, rel.port, msgRlyHello, nil, activeKey)
		_ = sendFramed(rel.ip, rel.port, msgRlyPort, nil, activeKey)

		var rlyMagic []byte
		var allocPort uint16
		portDeadline := time.Now().Add(1200 * time.Millisecond)
		portResend := time.Now().Add(400 * time.Millisecond)
		portResent := false

		for time.Now().Before(portDeadline) {
			if !portResent && time.Now().After(portResend) {
				portResent = true
				_ = sendFramed(rel.ip, rel.port, msgRlyPort, nil, activeKey)
			}
			_ = sock.pc.SetReadDeadline(time.Now().Add(180 * time.Millisecond))
			n, from, rerr := sock.pc.ReadFromUDP(buf)
			if rerr != nil {
				if ne, ok := rerr.(net.Error); ok && ne.Timeout() {
					continue
				}
				break
			}
			pkt, ok := decodePkt(buf[:n])
			if !ok {
				continue
			}
			if pkt[1] == msgP2PRdyUDP && wantDirect && !isDirAddr(from) {
				return finishDirect(from)
			}
			if pkt[1] == msgRlyPortAck && len(pkt) >= 10 && sock.addrMatchesIP(from, rel.ip) {
				rlyMagic = append([]byte(nil), pkt[4:8]...)
				allocPort = binary.BigEndian.Uint16(pkt[8:10])
				if allocPort > 0 {
					break
				}
			}
		}
		if len(rlyMagic) != 4 || allocPort == 0 {
			continue
		}

		// 3b. Ask directory servers to invite the camera to (rel.ip, allocPort, rlyMagic),
		// and simultaneously register our client side via RLY_PKT (flag=0).
		relIP4 := net.ParseIP(rel.ip).To4()
		if relIP4 == nil {
			continue
		}
		rlyReqBody := make([]byte, 40)
		copy(rlyReqBody[0:20], uidBytes)
		copy(rlyReqBody[20:36], packSockaddr(relIP4, allocPort))
		copy(rlyReqBody[36:40], rlyMagic)

		rlyPktBody := make([]byte, 28)
		copy(rlyPktBody[0:4], rlyMagic)
		copy(rlyPktBody[4:24], uidBytes)

		sendRlyReqAll := func() {
			for _, srv := range servers {
				_ = sendFramed(srv, directoryPort, msgRlyReq, rlyReqBody, activeKey)
			}
		}
		sendRlyReqAll()
		_ = sendFramed(rel.ip, allocPort, msgRlyPkt, rlyPktBody, activeKey)

		rdyDeadline := time.Now().Add(2800 * time.Millisecond)
		nextPkt := time.Now().Add(250 * time.Millisecond)
		nextReq := time.Now().Add(1000 * time.Millisecond)

		for time.Now().Before(rdyDeadline) {
			now := time.Now()
			if now.After(nextPkt) {
				_ = sendFramed(rel.ip, allocPort, msgRlyPkt, rlyPktBody, activeKey)
				nextPkt = now.Add(250 * time.Millisecond)
			}
			if now.After(nextReq) {
				sendRlyReqAll()
				nextReq = now.Add(1100 * time.Millisecond)
			}
			_ = sock.pc.SetReadDeadline(time.Now().Add(200 * time.Millisecond))
			n, from, rerr := sock.pc.ReadFromUDP(buf)
			if rerr != nil {
				if ne, ok := rerr.(net.Error); ok && ne.Timeout() {
					continue
				}
				break
			}
			pkt, ok := decodePkt(buf[:n])
			if !ok {
				continue
			}
			if pkt[1] == msgP2PRdyUDP && wantDirect && !isDirAddr(from) {
				return finishDirect(from)
			}
			if pkt[1] == msgRlyRdy && sock.addrMatchesIP(from, rel.ip) && from.Port == int(allocPort) {
				rdy := buildFrame(msgRlyRdy, uidBytes)
				if activeKey != "" {
					rdy = propEncrypt(activeKey, rdy)
				}
				_, _ = sock.pc.WriteToUDP(rdy, from)
				_, _ = sock.pc.WriteToUDP([]byte{magic, msgPing, 0, 0}, from)
				_ = sock.pc.SetDeadline(time.Time{})
				keepOpen = true
				return &udpConn{UDPConn: sock.pc, addr: from, strictAddr: true}, "relay", nil
			}
		}
	}

	return nil, "", errors.New("cs2: wan relay handshake timeout")
}
