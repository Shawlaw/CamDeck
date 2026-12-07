// Command camdeck-webrtc-probe is the synthetic WebRTC egress consumer used by
// engine/tests/multi_consumer.py (C10c).
//
// It is not built from this directory directly: the Python probe copies this file into
// a materialised engine source tree (<source>/cmd/camdeck-webrtc-probe/main.go) and
// builds it with that tree's pinned go.mod/go.sum, so no second dependency lock is
// introduced. It negotiates one recvonly video (optionally audio) session against the
// engine and reports the number of inbound RTP packets/bytes it actually received.
package main

import (
	"bytes"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"net/http"
	"os"
	"sync/atomic"
	"time"

	"github.com/pion/ice/v4"
	"github.com/pion/webrtc/v4"
)

type result struct {
	Name         string   `json:"name"`
	Stream       string   `json:"stream"`
	Status       int      `json:"status"`
	AnswerCodecs []string `json:"answer_codecs"`
	Candidates   int      `json:"candidates"`
	TrackOpened  bool     `json:"track_opened"`
	RTPPackets   int64    `json:"rtp_packets"`
	RTPBytes     int64    `json:"rtp_bytes"`
	VideoPackets int64    `json:"video_packets"`
	AudioPackets int64    `json:"audio_packets"`
	Frames       uint32   `json:"frames_decoded"`
	BytesRecv    uint64   `json:"bytes_received"`
	ConnState    string   `json:"connection_state"`
	Error        string   `json:"error,omitempty"`
}

func main() {
	name := flag.String("name", "c1", "consumer name")
	engine := flag.String("engine", "", "engine origin, e.g. http://127.0.0.1:1234")
	stream := flag.String("stream", "", "registered stream id")
	token := flag.String("token", "", "capability token")
	origin := flag.String("origin", "", "exact app origin for CORS")
	seconds := flag.Int("seconds", 6, "how long to receive media")
	audio := flag.Bool("audio", false, "also request audio")
	flag.Parse()

	res := result{Name: *name, Stream: *stream}
	fail := func(err error) {
		res.Error = err.Error()
		out, _ := json.Marshal(res)
		fmt.Println(string(out))
		os.Exit(0)
	}

	se := webrtc.SettingEngine{}
	se.SetIncludeLoopbackCandidate(true)
	se.SetICEMulticastDNSMode(ice.MulticastDNSModeDisabled)
	se.SetNetworkTypes([]webrtc.NetworkType{webrtc.NetworkTypeUDP4})
	api := webrtc.NewAPI(webrtc.WithSettingEngine(se))
	pc, err := api.NewPeerConnection(webrtc.Configuration{})
	if err != nil {
		fail(err)
	}
	defer pc.Close()

	var videoPackets, audioPackets, rtpBytes atomic.Int64
	var trackOpened atomic.Bool
	pc.OnTrack(func(track *webrtc.TrackRemote, receiver *webrtc.RTPReceiver) {
		trackOpened.Store(true)
		go func() {
			buf := make([]byte, 1500)
			for {
				n, _, readErr := track.Read(buf)
				if readErr != nil {
					return
				}
				if track.Kind() == webrtc.RTPCodecTypeVideo {
					videoPackets.Add(1)
				} else {
					audioPackets.Add(1)
				}
				rtpBytes.Add(int64(n))
			}
		}()
	})

	if _, err = pc.AddTransceiverFromKind(webrtc.RTPCodecTypeVideo,
		webrtc.RTPTransceiverInit{Direction: webrtc.RTPTransceiverDirectionRecvonly}); err != nil {
		fail(err)
	}
	if *audio {
		if _, err = pc.AddTransceiverFromKind(webrtc.RTPCodecTypeAudio,
			webrtc.RTPTransceiverInit{Direction: webrtc.RTPTransceiverDirectionRecvonly}); err != nil {
			fail(err)
		}
	}

	offer, err := pc.CreateOffer(nil)
	if err != nil {
		fail(err)
	}
	if err = pc.SetLocalDescription(offer); err != nil {
		fail(err)
	}
	<-webrtc.GatheringCompletePromise(pc)
	local := pc.LocalDescription()

	req, err := http.NewRequest(http.MethodPost,
		*engine+"/api/webrtc?src="+*stream, bytes.NewBufferString(local.SDP))
	if err != nil {
		fail(err)
	}
	req.Header.Set("Content-Type", "application/sdp")
	req.Header.Set("X-CamDeck-Capability", *token)
	if *origin != "" {
		req.Header.Set("Origin", *origin)
	}
	client := &http.Client{Timeout: 30 * time.Second}
	resp, err := client.Do(req)
	if err != nil {
		fail(err)
	}
	defer resp.Body.Close()
	res.Status = resp.StatusCode
	body, _ := io.ReadAll(resp.Body)
	if resp.StatusCode != http.StatusOK && resp.StatusCode != http.StatusCreated {
		res.Error = string(body)
		out, _ := json.Marshal(res)
		fmt.Println(string(out))
		return
	}
	for _, line := range bytes.Split(body, []byte("\n")) {
		line = bytes.TrimSpace(line)
		if bytes.HasPrefix(line, []byte("a=rtpmap:")) {
			res.AnswerCodecs = append(res.AnswerCodecs, string(line))
		}
		if bytes.HasPrefix(line, []byte("a=candidate:")) {
			res.Candidates++
		}
	}
	answer := webrtc.SessionDescription{Type: webrtc.SDPTypeAnswer, SDP: string(body)}
	if err = pc.SetRemoteDescription(answer); err != nil {
		fail(err)
	}

	deadline := time.Now().Add(time.Duration(*seconds) * time.Second)
	for time.Now().Before(deadline) {
		time.Sleep(250 * time.Millisecond)
	}
	res.TrackOpened = trackOpened.Load()
	res.RTPPackets = videoPackets.Load() + audioPackets.Load()
	res.VideoPackets = videoPackets.Load()
	res.AudioPackets = audioPackets.Load()
	res.RTPBytes = rtpBytes.Load()
	for _, stat := range pc.GetStats() {
		if inbound, ok := stat.(webrtc.InboundRTPStreamStats); ok {
			res.Frames += inbound.FramesDecoded
			res.BytesRecv += inbound.BytesReceived
		}
	}
	res.ConnState = pc.ConnectionState().String()
	out, _ := json.Marshal(res)
	fmt.Println(string(out))
}
