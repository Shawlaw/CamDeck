package main

/*
#include <stdlib.h>
*/
import "C"

import (
	"os"
	"runtime"
	"runtime/debug"
	"sync"

	"github.com/AlexxIT/go2rtc/internal/api"
	"github.com/AlexxIT/go2rtc/internal/app"
	"github.com/AlexxIT/go2rtc/internal/mjpeg"
	"github.com/AlexxIT/go2rtc/internal/onvif"
	"github.com/AlexxIT/go2rtc/internal/rtsp"
	"github.com/AlexxIT/go2rtc/internal/streams"
	"github.com/AlexxIT/go2rtc/internal/xiaomi"
)

var startOnce sync.Once

//export Go2RTCStart
func Go2RTCStart(configPath *C.char) C.int {
	cfg := ""
	if configPath != nil {
		cfg = C.GoString(configPath)
	}
	startOnce.Do(func() {
		// Keep embedded iOS engine ultra-cool: 1 Go P avoids dual P-core contention,
		// while kqueue/netpoll still multiplexes all 4 cameras concurrently with minimal GC churn.
		runtime.GOMAXPROCS(1)
		debug.SetGCPercent(250)
		debug.SetMemoryLimit(48 << 20)
		app.Version = "1.10.0-ios"
		if cfg != "" {
			os.Args = []string{"go2rtc", "-config", cfg}
		} else {
			os.Args = []string{"go2rtc"}
		}
		app.Init()
		api.Init()
		streams.Init()
		rtsp.Init()
		onvif.Init()
		mjpeg.Init()
		xiaomi.Init()
	})
	return 0
}

//export Go2RTCEnsureListeners
func Go2RTCEnsureListeners() C.int {
	if err := api.EnsureListener(); err != nil {
		return -1
	}
	if err := rtsp.EnsureListener(); err != nil {
		return -2
	}
	return 0
}

func main() {}
