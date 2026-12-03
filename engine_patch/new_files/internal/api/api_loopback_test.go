package api

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestMiddlewareLoopbackBlocksCrossSiteOriginAndFetchSite(t *testing.T) {
	called := 0
	h := middlewareLoopbackHost(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		called++
		w.WriteHeader(http.StatusOK)
	}))

	// 1. Cross-site simple POST (text/plain, no CORS preflight) to /api/config must be blocked
	req := httptest.NewRequest(http.MethodPost, "http://127.0.0.1:1984/api/config", strings.NewReader("streams:\n  pwn: exec:id\n"))
	req.Host = "127.0.0.1:1984"
	req.Header.Set("Content-Type", "text/plain")
	req.Header.Set("Origin", "https://evil.example")
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	if rec.Code != http.StatusForbidden {
		t.Fatalf("cross-site POST /api/config status=%d, want 403", rec.Code)
	}

	// 2. Cross-site WebSocket upgrade with evil Origin must be blocked
	wsReq := httptest.NewRequest(http.MethodGet, "http://127.0.0.1:1984/api/ws", nil)
	wsReq.Host = "127.0.0.1:1984"
	wsReq.Header.Set("Upgrade", "websocket")
	wsReq.Header.Set("Origin", "https://evil.example")
	wsRec := httptest.NewRecorder()
	h.ServeHTTP(wsRec, wsReq)
	if wsRec.Code != http.StatusForbidden {
		t.Fatalf("cross-site WS status=%d, want 403", wsRec.Code)
	}

	// 3. Sec-Fetch-Site: cross-site without Origin must also be blocked
	sfsReq := httptest.NewRequest(http.MethodPost, "http://127.0.0.1:1984/api/restart", nil)
	sfsReq.Host = "127.0.0.1:1984"
	sfsReq.Header.Set("Sec-Fetch-Site", "cross-site")
	sfsRec := httptest.NewRecorder()
	h.ServeHTTP(sfsRec, sfsReq)
	if sfsRec.Code != http.StatusForbidden {
		t.Fatalf("Sec-Fetch-Site=cross-site status=%d, want 403", sfsRec.Code)
	}

	// 4. DNS rebinding Host must be blocked
	rebReq := httptest.NewRequest(http.MethodGet, "http://rebind.example:1984/api/config", nil)
	rebReq.Host = "rebind.example:1984"
	rebRec := httptest.NewRecorder()
	h.ServeHTTP(rebRec, rebReq)
	if rebRec.Code != http.StatusForbidden {
		t.Fatalf("rebind Host status=%d, want 403", rebRec.Code)
	}

	if called != 0 {
		t.Fatalf("blocked requests invoked handler %d times", called)
	}

	// 5. Native client without Origin and loopback web UI origin must be allowed
	for _, tc := range []struct {
		name   string
		origin string
		sfs    string
	}{
		{"native_no_origin", "", ""},
		{"loopback_webui", "http://127.0.0.1:8787", "same-site"},
		{"localhost_webui", "http://localhost:8787", "same-site"},
	} {
		okReq := httptest.NewRequest(http.MethodPost, "http://127.0.0.1:1984/api/streams", nil)
		okReq.Host = "127.0.0.1:1984"
		if tc.origin != "" {
			okReq.Header.Set("Origin", tc.origin)
		}
		if tc.sfs != "" {
			okReq.Header.Set("Sec-Fetch-Site", tc.sfs)
		}
		okRec := httptest.NewRecorder()
		h.ServeHTTP(okRec, okReq)
		if okRec.Code != http.StatusOK {
			t.Fatalf("%s status=%d, want 200", tc.name, okRec.Code)
		}
	}
}
