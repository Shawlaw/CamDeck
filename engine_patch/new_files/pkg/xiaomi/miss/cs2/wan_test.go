package cs2

import (
	"bytes"
	"encoding/binary"
	"net"
	"testing"
)

func TestDecodeInitString(t *testing.T) {
	servers, key := DecodeInitString("EBGAEKBKKGJPGDJOEDHJFEEOHJNDHFNPHPFGBOCIAOJJLBLODCAECMOOGILJJGKEAMMMLNDJONMLBBCCJBNIJC")
	if key != "" {
		t.Fatalf("expected empty key, got %q", key)
	}
	want := []string{"110.43.39.143", "42.157.165.226", "110.43.68.171"}
	if len(servers) != len(want) {
		t.Fatalf("got %v, want %v", servers, want)
	}
	for i := range want {
		if servers[i] != want[i] {
			t.Fatalf("server[%d] = %q, want %q", i, servers[i], want[i])
		}
	}

	servers2, key2 := DecodeInitString("EDGKFOBBKJJGGKJMEOHEFMEBGJNOHONGHGFJBDDMABJHKHKMDLAODIPNGHLBIBLCAANKKJDKOINIBNCIJFMB:MYKEY")
	if key2 != "MYKEY" {
		t.Fatalf("expected key MYKEY, got %q", key2)
	}
	if len(servers2) != 3 || servers2[0] != "39.105.86.43" {
		t.Fatalf("unexpected servers2: %v", servers2)
	}

	if s, _ := DecodeInitString("bad!odd"); len(s) != 0 {
		t.Fatalf("expected nil on invalid init string, got %v", s)
	}
}

func TestPropCipherRoundTrip(t *testing.T) {
	plain := []byte{0xF1, 0x00, 0x00, 0x00, 0x12, 0x34, 0x56, 0x78}
	ct := propEncrypt("SAMPLEKEY", plain)
	if bytes.Equal(ct, plain) {
		t.Fatal("expected ciphertext to differ from plaintext")
	}
	pt := propDecrypt("SAMPLEKEY", ct)
	if !bytes.Equal(pt, plain) {
		t.Fatalf("round-trip mismatch: got %x want %x", pt, plain)
	}
}

func TestPackUIDAndSockaddr(t *testing.T) {
	uid, err := packUID("XMCNAO-123456-ABCDE")
	if err != nil {
		t.Fatalf("packUID error: %v", err)
	}
	if len(uid) != 20 {
		t.Fatalf("uid len = %d, want 20", len(uid))
	}
	if got := string(bytes.TrimRight(uid[0:8], "\x00")); got != "XMCNAO" {
		t.Fatalf("prefix = %q", got)
	}
	if got := binary.BigEndian.Uint32(uid[8:12]); got != 123456 {
		t.Fatalf("serial = %d", got)
	}
	if got := string(bytes.TrimRight(uid[12:20], "\x00")); got != "ABCDE" {
		t.Fatalf("check = %q", got)
	}

	ip := net.IPv4(42, 157, 165, 226)
	sa := packSockaddr(ip, 28512)
	gotIP, gotPort, ok := parseSockaddr(sa)
	if !ok || !gotIP.Equal(ip) || gotPort != 28512 {
		t.Fatalf("sockaddr round-trip failed: ip=%v port=%d ok=%v", gotIP, gotPort, ok)
	}
}

func TestHandshakeWANDirectP2P(t *testing.T) {
	dirPC, err := net.ListenUDP("udp4", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: 0})
	if err != nil {
		t.Fatal(err)
	}
	defer dirPC.Close()

	camPC, err := net.ListenUDP("udp4", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: 0})
	if err != nil {
		t.Fatal(err)
	}
	defer camPC.Close()

	camPort := uint16(camPC.LocalAddr().(*net.UDPAddr).Port)
	dirPortNum := uint16(dirPC.LocalAddr().(*net.UDPAddr).Port)
	uid, _ := packUID("XMCNAO-123456-ABCDE")

	// Mock directory server
	go func() {
		buf := make([]byte, 1500)
		for {
			n, from, err := dirPC.ReadFromUDP(buf)
			if err != nil {
				return
			}
			if n < 4 || buf[0] != magic {
				continue
			}
			switch buf[1] {
			case msgHello:
				ack := buildFrame(msgHelloAck, packSockaddr(net.IPv4(127, 0, 0, 1), uint16(from.Port)))
				_, _ = dirPC.WriteToUDP(ack, from)
			case msgP2PReq:
				_, _ = dirPC.WriteToUDP(buildFrame(msgP2PReqAck, []byte{0, 0, 0, 0}), from)
				_, _ = dirPC.WriteToUDP(buildFrame(msgPunchTo, packSockaddr(net.IPv4(127, 0, 0, 1), camPort)), from)
			}
		}
	}()

	// Mock camera answering punch -> P2P_RDY
	go func() {
		buf := make([]byte, 1500)
		for {
			n, from, err := camPC.ReadFromUDP(buf)
			if err != nil {
				return
			}
			if n >= 4 && buf[0] == magic && buf[1] == msgPunchPkt {
				_, _ = camPC.WriteToUDP(buildFrame(msgP2PRdyUDP, uid), from)
			}
		}
	}()

	conn, mode, err := handshakeWANWithServers([]string{"127.0.0.1"}, uid, "", "", "p2p", dirPortNum)
	if err != nil {
		t.Fatalf("WAN direct P2P failed: %v", err)
	}
	defer conn.Close()
	if mode != "p2p" {
		t.Fatalf("mode = %q, want p2p", mode)
	}
}

func TestHandshakeWANCloudRelay(t *testing.T) {
	dirPC, err := net.ListenUDP("udp4", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: 0})
	if err != nil {
		t.Fatal(err)
	}
	defer dirPC.Close()

	rlyCtrlPC, err := net.ListenUDP("udp4", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: 0})
	if err != nil {
		t.Fatal(err)
	}
	defer rlyCtrlPC.Close()

	rlyDataPC, err := net.ListenUDP("udp4", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: 0})
	if err != nil {
		t.Fatal(err)
	}
	defer rlyDataPC.Close()

	dirPortNum := uint16(dirPC.LocalAddr().(*net.UDPAddr).Port)
	rlyCtrlPort := uint16(rlyCtrlPC.LocalAddr().(*net.UDPAddr).Port)
	rlyDataPort := uint16(rlyDataPC.LocalAddr().(*net.UDPAddr).Port)
	uid, _ := packUID("XMCNAO-123456-ABCDE")
	magicTok := []byte{0x11, 0x22, 0x33, 0x44}

	// Mock directory server
	go func() {
		buf := make([]byte, 1500)
		for {
			n, from, err := dirPC.ReadFromUDP(buf)
			if err != nil {
				return
			}
			if n < 4 || buf[0] != magic {
				continue
			}
			switch buf[1] {
			case msgHello:
				_, _ = dirPC.WriteToUDP(buildFrame(msgHelloAck, packSockaddr(net.IPv4(127, 0, 0, 1), uint16(from.Port))), from)
			case msgListReq1:
				body := make([]byte, 4+16)
				body[0] = 1
				copy(body[4:20], packSockaddr(net.IPv4(127, 0, 0, 1), rlyCtrlPort))
				_, _ = dirPC.WriteToUDP(buildFrame(msgListReqAck, body), from)
			case msgRlyReq:
				_, _ = dirPC.WriteToUDP(buildFrame(msgRlyReqAck, []byte{0, 0, 0, 0}), from)
			}
		}
	}()

	// Mock relay control port (RLY_PORT -> RLY_PORT_ACK)
	go func() {
		buf := make([]byte, 1500)
		for {
			n, from, err := rlyCtrlPC.ReadFromUDP(buf)
			if err != nil {
				return
			}
			if n >= 4 && buf[0] == magic && buf[1] == msgRlyPort {
				ackBody := make([]byte, 8)
				copy(ackBody[0:4], magicTok)
				binary.BigEndian.PutUint16(ackBody[4:6], rlyDataPort)
				_, _ = rlyCtrlPC.WriteToUDP(buildFrame(msgRlyPortAck, ackBody), from)
			}
		}
	}()

	// Mock relay data port (RLY_PKT -> RLY_RDY)
	go func() {
		buf := make([]byte, 1500)
		for {
			n, from, err := rlyDataPC.ReadFromUDP(buf)
			if err != nil {
				return
			}
			if n >= 4 && buf[0] == magic && buf[1] == msgRlyPkt {
				_, _ = rlyDataPC.WriteToUDP(buildFrame(msgRlyRdy, uid), from)
			}
		}
	}()

	conn, mode, err := handshakeWANWithServers([]string{"127.0.0.1"}, uid, "", "", "relay", dirPortNum)
	if err != nil {
		t.Fatalf("WAN relay failed: %v", err)
	}
	defer conn.Close()
	if mode != "relay" {
		t.Fatalf("mode = %q, want relay", mode)
	}
}
