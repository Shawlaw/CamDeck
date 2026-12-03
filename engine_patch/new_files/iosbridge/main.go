package main

/*
#include <stdlib.h>
*/
import "C"

import (
	"os"
	"sync"

	"github.com/AlexxIT/go2rtc/internal/api"
	"github.com/AlexxIT/go2rtc/internal/app"
	"github.com/AlexxIT/go2rtc/internal/mjpeg"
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
