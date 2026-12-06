package miss

import (
	"encoding/binary"
	"io"
	"net"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/AlexxIT/go2rtc/pkg/core"
	"github.com/AlexxIT/go2rtc/pkg/h264"
	"github.com/AlexxIT/go2rtc/pkg/h265"
	"github.com/AlexxIT/go2rtc/pkg/xiaomi/crypto"
)

func TestPlaybackWaitsForTransportReadiness(t *testing.T) {
	codec := &core.Codec{Name: core.CodecH265, ClockRate: 90000}
	media := &core.Media{Kind: core.KindVideo, Codecs: []*core.Codec{codec}}
	receiver := core.NewReceiver(media, codec)
	producer := &Producer{Connection: core.Connection{Receivers: []*core.Receiver{receiver}}}
	var ready atomic.Bool
	sender := core.NewSender(media, codec)
	sender.Ready = ready.Load
	sender.Bind(receiver)
	t.Cleanup(sender.Close)
	if producer.hasActiveVideoSender() {
		t.Fatal("an attached sender before RTSP PLAY must not consume the cached IDR")
	}
	ready.Store(true)
	if !producer.hasActiveVideoSender() {
		t.Fatal("sender after RTSP PLAY should accept the cached IDR")
	}
}

func TestLiveSwitchAcceptsKeyframesWithoutParameterSets(t *testing.T) {
	for _, tc := range []struct {
		name    string
		codec   uint32
		payload []byte
	}{
		{"h264_idr", codecH264, []byte{0, 0, 0, 1, h264.NALUTypeIFrame, 0x80}},
		{"h265_idr", codecH265, []byte{0, 0, 0, 1, h265.NALUTypeIFrame << 1, 1, 0x80}},
		{"h265_aud_then_idr", codecH265, []byte{0, 0, 0, 1, 35 << 1, 1, 0x80, 0, 0, 0, 1, h265.NALUTypeIFrame2 << 1, 1, 0x80}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			p := &Producer{}
			p.speed.Store(1)
			p.seeking.Store(true)
			var audioTS uint32
			p.dispatchPacket(&Packet{CodecID: tc.codec, Payload: tc.payload, TimestampS: 123456, Timestamp: 1000}, &audioTS)
			if p.seeking.Load() || p.videoSeq != 1 {
				t.Fatal("live IDR was discarded while waiting for parameter sets")
			}
		})
	}
}

func TestLiveSwitchDistinguishesCurrentEpochFromStalePlayback(t *testing.T) {
	for _, tc := range []struct {
		name     string
		ts       uint32
		accepted bool
	}{
		{"live_uptime", 123456, true},
		{"live_epoch", uint32(time.Now().Unix()), true},
		{"stale_playback", uint32(time.Now().Add(-30 * time.Minute).Unix()), false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			p := &Producer{}
			p.speed.Store(1)
			p.seeking.Store(true)
			var audioTS uint32
			p.dispatchPacket(&Packet{
				CodecID:    codecH265,
				Payload:    []byte{0, 0, 0, 1, h265.NALUTypeIFrame << 1, 1, 0x80},
				TimestampS: tc.ts,
				Timestamp:  1000,
			}, &audioTS)
			if got := !p.seeking.Load(); got != tc.accepted {
				t.Fatalf("accepted=%v, want %v", got, tc.accepted)
			}
		})
	}
}

type fakeConn struct {
	packets []struct {
		hdr     []byte
		payload []byte
	}
	idx int
}

func (f *fakeConn) Protocol() string                     { return "fake" }
func (f *fakeConn) Version() string                      { return "fake" }
func (f *fakeConn) ReadCommand() (uint32, []byte, error) { return 0, nil, io.EOF }
func (f *fakeConn) WriteCommand(uint32, []byte) error    { return nil }
func (f *fakeConn) WritePacket([]byte, []byte) error     { return nil }
func (f *fakeConn) RemoteAddr() net.Addr                 { return &net.TCPAddr{} }
func (f *fakeConn) SetDeadline(time.Time) error          { return nil }
func (f *fakeConn) Close() error                         { return nil }
func (f *fakeConn) ReadPacket() ([]byte, []byte, error) {
	if f.idx >= len(f.packets) {
		return nil, nil, io.EOF
	}
	p := f.packets[f.idx]
	f.idx++
	return p.hdr, p.payload, nil
}

func makeFakePacket(t *testing.T, key []byte, codecID uint32, ts uint64, raw []byte) ([]byte, []byte) {
	t.Helper()
	enc, err := crypto.Encode(raw, key)
	if err != nil {
		t.Fatalf("encode failed: %v", err)
	}
	hdr := make([]byte, hdrSize)
	binary.LittleEndian.PutUint32(hdr[0:], uint32(len(enc)))
	binary.LittleEndian.PutUint32(hdr[4:], codecID)
	binary.LittleEndian.PutUint64(hdr[16:], ts)
	return hdr, enc
}

func TestLiveProbePreservesInitialKeyframeAndStartReplaysIt(t *testing.T) {
	key := make([]byte, 32)
	for i := range key {
		key[i] = byte(i + 1)
	}
	// Minimal Annex-B H.265 VPS+SPS+PPS+IDR packet, followed by P-frame and PCMA audio
	pFrame := []byte{0, 0, 0, 1, 1 << 1, 1, 0xAA}
	vpsIdr := []byte{
		0, 0, 0, 1, h265.NALUTypeVPS << 1, 1, 0x0C, 0x01,
		0, 0, 0, 1, h265.NALUTypeSPS << 1, 1, 0x01, 0x01,
		0, 0, 0, 1, h265.NALUTypePPS << 1, 1, 0xC0, 0xF3,
		0, 0, 0, 1, h265.NALUTypeIFrame << 1, 1, 0xAF,
	}
	audioRaw := []byte{0xD5, 0xD5, 0xD5, 0xD5}

	fc := &fakeConn{}
	for _, item := range []struct {
		codec uint32
		ts    uint64
		raw   []byte
	}{
		{codecH265, 1000, pFrame},   // leading P-frame before first keyframe: skipped
		{codecH265, 1040, vpsIdr},   // initial keyframe: MUST be saved
		{codecH265, 1080, pFrame},   // following P-frame: saved
		{codecPCMA, 1080, audioRaw}, // audio discovery completes probe
	} {
		hdr, enc := makeFakePacket(t, key, item.codec, item.ts, item.raw)
		fc.packets = append(fc.packets, struct {
			hdr     []byte
			payload []byte
		}{hdr: hdr, payload: enc})
	}

	client := &Client{Conn: fc, key: key}
	medias, initPkts, err := probe(client, true)
	if err != nil {
		t.Fatalf("probe failed: %v", err)
	}
	if len(medias) < 2 {
		t.Fatalf("expected video+audio medias, got %d", len(medias))
	}
	if len(initPkts) != 3 {
		t.Fatalf("expected 3 preserved init packets (IDR, P, audio), got %d", len(initPkts))
	}
	if initPkts[0].Timestamp != 1040 {
		t.Fatalf("expected first preserved packet to be IDR at ts=1040, got %d", initPkts[0].Timestamp)
	}

	// Verify Start() replays live initPkts once the video sender becomes ready
	vcodec := &core.Codec{Name: core.CodecH265, ClockRate: 90000}
	vmedia := &core.Media{Kind: core.KindVideo, Codecs: []*core.Codec{vcodec}}
	receiver := core.NewReceiver(vmedia, vcodec)
	var ready atomic.Bool
	var received atomic.Int32
	sender := core.NewSender(vmedia, vcodec)
	sender.Ready = ready.Load
	sender.Handler = func(_ *core.Packet) {
		received.Add(1)
	}
	sender.Bind(receiver)
	sender.Start()
	t.Cleanup(sender.Close)

	p := &Producer{
		Connection: core.Connection{Receivers: []*core.Receiver{receiver}},
		client:     client,
		initPkts:   initPkts,
	}
	p.speed.Store(1)

	go func() {
		time.Sleep(25 * time.Millisecond)
		ready.Store(true)
	}()

	_ = p.Start()
	deadline := time.Now().Add(500 * time.Millisecond)
	for received.Load() < 2 && time.Now().Before(deadline) {
		time.Sleep(5 * time.Millisecond)
	}
	if got := received.Load(); got != 2 {
		t.Fatalf("expected 2 replayed live video packets (IDR + P), got %d (videoSeq=%d, senderPackets=%d)", got, p.videoSeq, sender.Packets)
	}
}

func TestLiveSwitchAcceptsCameraRTCDriftAndRejectsNearPrevPlayback(t *testing.T) {
	now := time.Now().Unix()
	prevPB := uint32(now - 3600) // 1 hour ago playback

	// 1. Stale playback tail right next to prevPB during grace period must be rejected
	p1 := &Producer{}
	p1.speed.Store(1)
	p1.seeking.Store(true)
	p1.prevPlaybackTS.Store(prevPB)
	p1.liveSwitchWall.Store(time.Now().UnixNano())
	var audioTS uint32
	p1.dispatchPacket(&Packet{
		CodecID:    codecH265,
		Payload:    []byte{0, 0, 0, 1, h265.NALUTypeIFrame << 1, 1, 0x80},
		TimestampS: prevPB + 2,
		Timestamp:  1000,
	}, &audioTS)
	if !p1.seeking.Load() {
		t.Fatal("stale playback tail near prevPlaybackTS during grace window should be rejected")
	}

	// 2. Live IDR with camera RTC drifted +120s from host wall clock must be accepted immediately
	p1.dispatchPacket(&Packet{
		CodecID:    codecH265,
		Payload:    []byte{0, 0, 0, 1, h265.NALUTypeIFrame << 1, 1, 0x80},
		TimestampS: uint32(now + 120),
		Timestamp:  2000,
	}, &audioTS)
	if p1.seeking.Load() {
		t.Fatal("live IDR with +120s camera RTC drift was wrongly rejected")
	}

	// 3. Even if camera RTC is wildly drifted (within old playback range), after grace window it must be accepted
	p2 := &Producer{}
	p2.speed.Store(1)
	p2.seeking.Store(true)
	p2.prevPlaybackTS.Store(prevPB)
	p2.liveSwitchWall.Store(time.Now().Add(-800 * time.Millisecond).UnixNano())
	p2.dispatchPacket(&Packet{
		CodecID:    codecH265,
		Payload:    []byte{0, 0, 0, 1, h265.NALUTypeIFrame << 1, 1, 0x80},
		TimestampS: prevPB + 3,
		Timestamp:  3000,
	}, &audioTS)
	if p2.seeking.Load() {
		t.Fatal("live IDR after grace window should always be accepted")
	}
}

func TestResolvePlaybackTargetEmptyCardAndBoundarySemantics(t *testing.T) {
	did := "test_did_bounds_1"
	CacheSDTimeline(did, []SDRecordSegment{
		{Start: 1000, Duration: 60},
		{Start: 2000, Duration: 2},
		{Start: 3000, Duration: 60},
	})

	// Past end of last segment should snap near end (en-2), not jump back to segment start
	fs, off, empty, ok := resolvePlaybackTarget(did, 3500)
	if !ok || empty || fs != 3000 || off != 58 {
		t.Fatalf("past-end got (%d,%d,empty=%v,ok=%v), want (3000,58,false,true)", fs, off, empty, ok)
	}

	// Short 2s segment must never yield out-of-segment offset
	fs, off, empty, ok = resolvePlaybackTarget(did, 2003)
	if !ok || empty || fs != 2000 || off != 0 {
		t.Fatalf("short-seg got (%d,%d,empty=%v,ok=%v), want (2000,0,false,true)", fs, off, empty, ok)
	}

	// Caching empty slice must clear stale entries and report cachedEmpty=true
	CacheSDTimeline(did, nil)
	_, _, empty, ok = resolvePlaybackTarget(did, 3010)
	if ok || !empty {
		t.Fatalf("empty-card got (empty=%v,ok=%v), want (true,false)", empty, ok)
	}
}

func TestHasActiveVideoSenderConcurrentWithGetTrackRace(t *testing.T) {
	codec := &core.Codec{Name: core.CodecH265, ClockRate: 90000}
	media := &core.Media{Kind: core.KindVideo, Codecs: []*core.Codec{codec}}
	p := &Producer{}
	done := make(chan struct{})
	go func() {
		defer close(done)
		for i := 0; i < 200; i++ {
			_, _ = p.GetTrack(media, &core.Codec{Name: core.CodecH265, ClockRate: 90000})
		}
	}()
	for i := 0; i < 200; i++ {
		_ = p.hasActiveVideoSender()
	}
	<-done
}

type captureCmdConn struct {
	fakeConn
	cmds []struct {
		id   uint32
		data []byte
	}
}

func (c *captureCmdConn) WriteCommand(id uint32, data []byte) error {
	cp := append([]byte(nil), data...)
	c.cmds = append(c.cmds, struct {
		id   uint32
		data []byte
	}{id: id, data: cp})
	return nil
}

func TestMoveMotorAndMoveActive(t *testing.T) {
	key := make([]byte, 32)
	for i := range key {
		key[i] = byte(i + 1)
	}
	conn := &captureCmdConn{}
	cli := &Client{Conn: conn, key: key, model: "chuangmi.camera.079ac1"}
	did := "test_ptz_did_079ac1"
	p := &Producer{client: cli, did: did}

	sessionMu.Lock()
	activeSessions[did] = p
	sessionMu.Unlock()
	t.Cleanup(func() {
		sessionMu.Lock()
		delete(activeSessions, did)
		sessionMu.Unlock()
	})

	cases := []struct {
		dir  string
		want string
	}{
		{"left", `{"operation":1}`},
		{"right", `{"operation":2}`},
		{"up", `{"operation":3}`},
		{"down", `{"operation":4}`},
		{"stop", `{"operation":-1001}`},
		{"calibrate", `{"operation":5}`},
	}
	for idx, tc := range cases {
		if err := MoveActive(did, tc.dir); err != nil {
			t.Fatalf("MoveActive(%q) failed: %v", tc.dir, err)
		}
		if len(conn.cmds) != idx+1 {
			t.Fatalf("expected %d cmds, got %d", idx+1, len(conn.cmds))
		}
		got := conn.cmds[idx]
		if got.id != cmdEncoded {
			t.Fatalf("cmd id=%#x, want %#x", got.id, cmdEncoded)
		}
		dec, err := crypto.Decode(got.data, key)
		if err != nil {
			t.Fatalf("decode failed: %v", err)
		}
		if len(dec) < 4 || binary.BigEndian.Uint32(dec[:4]) != cmdMotorReq {
			t.Fatalf("inner cmd=%x, want cmdMotorReq", dec)
		}
		if string(dec[4:]) != tc.want {
			t.Fatalf("dir=%q payload=%q, want %q", tc.dir, string(dec[4:]), tc.want)
		}
	}
	if err := MoveActive(did, "bogus"); err == nil {
		t.Fatal("expected error for invalid direction")
	}
}

func TestProbeWithAudioHintReturnsImmediatelyOnFirstKeyframe(t *testing.T) {
	key := make([]byte, 32)
	for i := range key {
		key[i] = byte(i + 7)
	}
	vpsIdr := []byte{
		0, 0, 0, 1, h265.NALUTypeVPS << 1, 1, 0x0C, 0x01,
		0, 0, 0, 1, h265.NALUTypeSPS << 1, 1, 0x01, 0x01,
		0, 0, 0, 1, h265.NALUTypePPS << 1, 1, 0xC0, 0xF3,
		0, 0, 0, 1, h265.NALUTypeIFrame << 1, 1, 0xAF,
	}
	pFrame := []byte{0, 0, 0, 1, 1 << 1, 1, 0xBB}

	fc := &fakeConn{}
	for _, item := range []struct {
		codec uint32
		ts    uint64
		raw   []byte
	}{
		{codecH265, 2000, vpsIdr},
		{codecH265, 2040, pFrame},
	} {
		hdr, enc := makeFakePacket(t, key, item.codec, item.ts, item.raw)
		fc.packets = append(fc.packets, struct {
			hdr     []byte
			payload []byte
		}{hdr: hdr, payload: enc})
	}

	did := "test-audio-hint-did"
	hint := parseAudioCodecHint("opus")
	if hint == nil || hint.Name != core.CodecOpus {
		t.Fatalf("unexpected parsed hint: %+v", hint)
	}
	CacheAudioCodec(did, hint)
	cached := getCachedAudioCodec(did)
	if cached == nil || cached.Name != core.CodecOpus {
		t.Fatalf("expected cached opus codec, got %+v", cached)
	}

	client := &Client{Conn: fc, key: key}
	medias, initPkts, err := probeWithAudioHint(client, true, cached)
	if err != nil {
		t.Fatalf("probeWithAudioHint failed: %v", err)
	}
	if fc.idx != 1 {
		t.Fatalf("expected probeWithAudioHint to stop immediately after 1st keyframe (idx=1), read %d packets", fc.idx)
	}
	if len(initPkts) != 1 {
		t.Fatalf("expected 1 saved keyframe, got %d", len(initPkts))
	}
	hasAudio := false
	for _, m := range medias {
		if m.Kind == core.KindAudio && m.Direction == core.DirectionRecvonly && len(m.Codecs) == 1 && m.Codecs[0].Name == core.CodecOpus {
			hasAudio = true
		}
	}
	if !hasAudio {
		t.Fatalf("expected audio media in SDP when cachedAudio hint provided, got %+v", medias)
	}
}

func TestDualChannelSessionIsolation(t *testing.T) {
	key := make([]byte, 32)
	for i := range key {
		key[i] = byte(i + 3)
	}
	conn1 := &captureCmdConn{}
	conn2 := &captureCmdConn{}
	cli1 := &Client{Conn: conn1, key: key, model: "isa.camera.hlmax"}
	cli2 := &Client{Conn: conn2, key: key, model: "isa.camera.hlmax"}

	did := "test_dual_did_hlmax"
	p1 := &Producer{client: cli1, did: did, channel: "", quality: "4", audio: "1"}
	p2 := &Producer{client: cli2, did: did, channel: "2", quality: "4", audio: "1"}
	p1.isPlayback.Store(true)
	p1.currentTS.Store(1700000100)
	p1.speed.Store(4)
	p2.isPlayback.Store(false)
	p2.speed.Store(1)

	k1 := sessionKey(did, p1.channel)
	k2 := sessionKey(did, p2.channel)
	if k1 != did || k2 != did+"#2" {
		t.Fatalf("unexpected session keys: k1=%q k2=%q", k1, k2)
	}

	sessionMu.Lock()
	activeSessions[k1] = p1
	activeSessions[k2] = p2
	sessionMu.Unlock()
	t.Cleanup(func() {
		sessionMu.Lock()
		delete(activeSessions, k1)
		delete(activeSessions, k2)
		sessionMu.Unlock()
	})

	pos1 := GetPlaybackPos(did)
	pos2 := GetPlaybackPos(did, "2")
	if !pos1.Active || !pos1.IsPlayback || pos1.Timestamp != 1700000100 || pos1.Speed != 4 {
		t.Fatalf("unexpected ch1 pos: %+v", pos1)
	}
	if !pos2.Active || pos2.IsPlayback || pos2.Speed != 1 {
		t.Fatalf("unexpected ch2 pos: %+v", pos2)
	}

	// Verify LiveActive on channel 2 sends videoquality2 without touching channel 1
	if err := LiveActive(did, "2"); err != nil {
		t.Fatalf("LiveActive ch2 failed: %v", err)
	}
	if len(conn1.cmds) != 0 {
		t.Fatalf("expected ch1 untouched when ch2 switches to live, got %d cmds", len(conn1.cmds))
	}
	if len(conn2.cmds) == 0 {
		t.Fatal("expected StartMedia command on ch2")
	}
	lastCh2, err := crypto.Decode(conn2.cmds[len(conn2.cmds)-1].data, key)
	if err != nil {
		t.Fatalf("decode ch2 cmd failed: %v", err)
	}
	if got := string(lastCh2[4:]); got != `{"videoquality":-1,"videoquality2":4,"enableaudio":1}` {
		t.Fatalf("ch2 StartMedia payload=%q, want videoquality2=4", got)
	}

	// MoveActive prefers primary PTZ channel when both are active
	if err := MoveActive(did, "left"); err != nil {
		t.Fatalf("MoveActive with primary active failed: %v", err)
	}
	if len(conn1.cmds) != 1 {
		t.Fatalf("expected PTZ sent on primary ch1, got ch1=%d", len(conn1.cmds))
	}

	// Unregistering ch1 must keep ch2 alive and let MoveActive fall back to ch2
	p1.unregisterSession()
	if GetPlaybackPos(did).Active {
		t.Fatal("expected ch1 inactive after unregister")
	}
	if !GetPlaybackPos(did, "2").Active {
		t.Fatal("expected ch2 still active after ch1 unregister")
	}
	prevCh2 := len(conn2.cmds)
	if err := MoveActive(did, "right"); err != nil {
		t.Fatalf("MoveActive fallback to ch2 failed: %v", err)
	}
	if len(conn2.cmds) != prevCh2+1 {
		t.Fatalf("expected PTZ fallback on ch2, got %d -> %d", prevCh2, len(conn2.cmds))
	}

	p2.unregisterSession()
	if GetPlaybackPos(did, "2").Active {
		t.Fatal("expected ch2 inactive after unregister")
	}
}

func TestDualChannelSDTimelineAndPlaybackPayloads(t *testing.T) {
	req0 := buildSDTimelineRequest(0, 4)
	if len(req0) != 4 || binary.LittleEndian.Uint32(req0[:4]) != 6 {
		t.Fatalf("unexpected ch0 RDT-6 request: %x", req0)
	}
	req32 := buildSDTimelineRequest(10, 32)
	if len(req32) != 32 ||
		binary.LittleEndian.Uint32(req32[0:4]) != 6 ||
		binary.LittleEndian.Uint32(req32[4:8]) != 0 ||
		binary.LittleEndian.Uint32(req32[16:20]) != 10 {
		t.Fatalf("unexpected ch10 32B RDT-6 request: %x", req32)
	}
	req24 := buildSDTimelineRequest(10, 24)
	if len(req24) != 24 ||
		binary.LittleEndian.Uint32(req24[0:4]) != 6 ||
		binary.LittleEndian.Uint32(req24[4:8]) != 0 ||
		binary.LittleEndian.Uint32(req24[16:20]) != 10 {
		t.Fatalf("unexpected ch10 24B RDT-6 request: %x", req24)
	}

	did := "test_dual_sd_did"
	// Channel 0 and Channel 10 have different clip start boundaries on dual-lens SD cards
	CacheSDTimeline(did, []SDRecordSegment{{Start: 1796550005, Duration: 60, Type: 0}})
	CacheSDTimeline(did, []SDRecordSegment{{Start: 1796550018, Duration: 60, Type: 1}}, "2")

	key := make([]byte, 32)
	for i := range key {
		key[i] = byte(i + 11)
	}
	conn0 := &captureCmdConn{}
	conn2 := &captureCmdConn{}
	p0 := &Producer{client: &Client{Conn: conn0, key: key, model: "isa.camera.hlmax"}, did: did, channel: ""}
	p2 := &Producer{client: &Client{Conn: conn2, key: key, model: "isa.camera.hlmax"}, did: did, channel: "2"}

	sessionMu.Lock()
	activeSessions[sessionKey(did, "")] = p0
	activeSessions[sessionKey(did, "2")] = p2
	sessionMu.Unlock()
	t.Cleanup(func() {
		sessionMu.Lock()
		delete(activeSessions, sessionKey(did, ""))
		delete(activeSessions, sessionKey(did, "2"))
		sessionMu.Unlock()
	})

	fs0, off0, err := SeekActive(did, 1796550030, 1)
	if err != nil {
		t.Fatalf("SeekActive ch0 failed: %v", err)
	}
	if fs0 != 1796550005 || off0 != 25 {
		t.Fatalf("ch0 snapped to (%d, %d), want (1796550005, 25)", fs0, off0)
	}
	dec0, err := crypto.Decode(conn0.cmds[len(conn0.cmds)-1].data, key)
	if err != nil {
		t.Fatalf("decode ch0 playback cmd failed: %v", err)
	}
	want0 := `{"sessionid":1796550005,"starttime":1796550005,"endtime":0,"autoswitchtolive":1,"offset":25,"speed":1}`
	if got := string(dec0[4:]); got != want0 {
		t.Fatalf("ch0 playback json=%s, want %s", got, want0)
	}

	fs2, off2, err := SeekActive(did, 1796550030, 4, "2")
	if err != nil {
		t.Fatalf("SeekActive ch2 failed: %v", err)
	}
	if fs2 != 1796550018 || off2 != 12 {
		t.Fatalf("ch2 snapped to (%d, %d), want (1796550018, 12)", fs2, off2)
	}
	dec2, err := crypto.Decode(conn2.cmds[len(conn2.cmds)-1].data, key)
	if err != nil {
		t.Fatalf("decode ch2 playback cmd failed: %v", err)
	}
	want2 := `{"sessionid":1796550018,"starttime":[1796550018],"endtime":[0],"offset":[12],"speed":[4],"channel":[10],"avchannelmerge":1,"autoswitchtolive":1}`
	if got := string(dec2[4:]); got != want2 {
		t.Fatalf("ch2 playback json=%s, want %s", got, want2)
	}
}

func TestFastForwardWallClockPacingEliminatesGopFreezes(t *testing.T) {
	vcodec := &core.Codec{Name: core.CodecH265, ClockRate: 90000}
	vmedia := &core.Media{Kind: core.KindVideo, Codecs: []*core.Codec{vcodec}}
	receiver := core.NewReceiver(vmedia, vcodec)

	var rtpTS []uint32
	var mu sync.Mutex
	var ready atomic.Bool
	ready.Store(true)
	sender := core.NewSender(vmedia, vcodec)
	sender.Ready = ready.Load
	sender.Handler = func(pkt *core.Packet) {
		mu.Lock()
		rtpTS = append(rtpTS, pkt.Timestamp)
		mu.Unlock()
	}
	sender.Bind(receiver)
	sender.Start()
	t.Cleanup(sender.Close)

	p := &Producer{Connection: core.Connection{Receivers: []*core.Receiver{receiver}}}
	p.isPlayback.Store(true)
	p.speed.Store(4)

	keyPayload := []byte{0, 0, 0, 1, h265.NALUTypeIFrame << 1, 1, 0xAF}
	pPayload := []byte{0, 0, 0, 1, 1 << 1, 1, 0xAA}
	var audioTS uint32

	// Simulate Chuangmi 4x GOP-skipping stream: steady 40ms arrival, 50ms raw TS in-GOP, +4000ms jump at GOP boundary
	rawTS := uint64(10000)
	for i := 0; i < 12; i++ {
		if i > 0 {
			time.Sleep(40 * time.Millisecond)
		}
		payload := pPayload
		if i == 0 || i == 6 {
			payload = keyPayload
			if i == 6 {
				rawTS += 4000 // +4s recording skip at GOP jump!
			}
		} else {
			rawTS += 50
		}
		p.dispatchPacket(&Packet{
			CodecID:    codecH265,
			Payload:    payload,
			TimestampS: 1796570000 + uint32(rawTS/1000),
			Timestamp:  rawTS,
		}, &audioTS)
	}

	deadline := time.Now().Add(400 * time.Millisecond)
	for time.Now().Before(deadline) {
		mu.Lock()
		n := len(rtpTS)
		mu.Unlock()
		if n >= 12 {
			break
		}
		time.Sleep(5 * time.Millisecond)
	}

	mu.Lock()
	defer mu.Unlock()
	if len(rtpTS) != 12 {
		t.Fatalf("expected 12 video packets, got %d", len(rtpTS))
	}
	if !p.ffHasPFrames {
		t.Fatal("expected ffHasPFrames=true after continuous P-frames")
	}
	// Verify NO giant 500ms-1000ms PTS jump at the GOP boundary (i=6) and smooth ~40ms cadence
	for i := 1; i < len(rtpTS); i++ {
		deltaMS := float64(rtpTS[i]-rtpTS[i-1]) / 90.0
		if deltaMS < 15.0 || deltaMS > 100.0 {
			t.Fatalf("frame %d dPTS=%.1fms out of smooth [15..100]ms range (GOP freeze bug!)", i, deltaMS)
		}
	}
}
