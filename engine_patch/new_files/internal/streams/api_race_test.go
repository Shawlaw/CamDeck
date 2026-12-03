package streams

import (
	"encoding/json"
	"fmt"
	"net/http/httptest"
	"os"
	"path/filepath"
	"sync"
	"testing"

	"github.com/AlexxIT/go2rtc/internal/app"
	"github.com/AlexxIT/go2rtc/pkg/core"
)

func TestAPIStreamsConcurrentMutationsNoRace(t *testing.T) {
	HandleFunc("mockrace", func(url string) (core.Producer, error) {
		return nil, nil
	})
	var wg sync.WaitGroup
	for g := 0; g < 8; g++ {
		wg.Add(1)
		go func(id int) {
			defer wg.Done()
			for i := 0; i < 40; i++ {
				name := fmt.Sprintf("cam_%d_%d", id, i%5)
				reqPatch := httptest.NewRequest("PATCH", "/api/streams?name="+name+"&src=mockrace://host", nil)
				apiStreams(httptest.NewRecorder(), reqPatch)

				reqList := httptest.NewRequest("GET", "/api/streams", nil)
				apiStreams(httptest.NewRecorder(), reqList)

				reqGet := httptest.NewRequest("GET", "/api/streams?src="+name, nil)
				apiStreams(httptest.NewRecorder(), reqGet)

				reqDel := httptest.NewRequest("DELETE", "/api/streams?src="+name, nil)
				apiStreams(httptest.NewRecorder(), reqDel)
			}
		}(g)
	}
	wg.Wait()
}

type mockConnectedProducer struct {
	core.Connection
}

func (*mockConnectedProducer) Start() error { return nil }

func TestProducerMarshalJSONPreservesURLWhileConnected(t *testing.T) {
	p := &Producer{
		url:  "xiaomi://12345:cn@192.168.1.50?did=999&subtype=4",
		conn: &mockConnectedProducer{Connection: core.Connection{ID: 7, FormatName: "xiaomi/miss"}},
	}
	raw, err := json.Marshal(p)
	if err != nil {
		t.Fatalf("marshal failed: %v", err)
	}
	var out map[string]any
	if err := json.Unmarshal(raw, &out); err != nil {
		t.Fatalf("unmarshal failed: %v", err)
	}
	if got := out["url"]; got != p.url {
		t.Fatalf("connected producer url=%v, want %q", got, p.url)
	}
	if got := out["format_name"]; got != "xiaomi/miss" {
		t.Fatalf("connected producer format_name=%v, want xiaomi/miss", got)
	}
}

func TestWriteConfigFile0600TightensExisting0644(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "go2rtc.yaml")
	if err := os.WriteFile(path, []byte("old: 1\n"), 0644); err != nil {
		t.Fatalf("seed write failed: %v", err)
	}
	if err := os.Chmod(path, 0644); err != nil {
		t.Fatalf("chmod failed: %v", err)
	}
	if err := app.WriteConfigFile0600(path, []byte("xiaomi:\n  '1': 'secret'\n")); err != nil {
		t.Fatalf("WriteConfigFile0600 failed: %v", err)
	}
	st, err := os.Stat(path)
	if err != nil {
		t.Fatalf("stat failed: %v", err)
	}
	if perm := st.Mode().Perm(); perm != 0600 {
		t.Fatalf("file mode = %04o, want 0600", perm)
	}
}
