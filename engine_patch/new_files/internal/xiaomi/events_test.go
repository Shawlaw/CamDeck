package xiaomi

import (
	"bytes"
	"crypto/aes"
	"crypto/cipher"
	"encoding/binary"
	"testing"
)

func TestTranslateEventType(t *testing.T) {
	if got := translateEventType("Pass"); got != "有人经过" {
		t.Fatalf("Pass -> %q", got)
	}
	if got := translateEventType("Pass:Stay"); got != "有人经过 · 有人逗留" {
		t.Fatalf("Pass:Stay -> %q", got)
	}
	if got := translateEventType("Ring"); got != "有人按铃" {
		t.Fatalf("Ring -> %q", got)
	}
	if got := translateEventType(""); got != "门前动态" {
		t.Fatalf("empty -> %q", got)
	}
}

func TestIsDoorbellModel(t *testing.T) {
	if !isDoorbellModel("madv.cateye.dlc5jz") {
		t.Fatal("expected madv.cateye.dlc5jz to be doorbell")
	}
	if isDoorbellModel("chuangmi.camera.079ac1") {
		t.Fatal("expected chuangmi.camera.079ac1 not to be doorbell")
	}
}

func TestAESCBCDecryptPKCS7(t *testing.T) {
	key := []byte("0123456789abcdef")
	iv := []byte("fedcba9876543210")
	plain := []byte("hello doorbell video clip!")
	padLen := aes.BlockSize - (len(plain) % aes.BlockSize)
	padded := append(append([]byte(nil), plain...), bytes.Repeat([]byte{byte(padLen)}, padLen)...)
	blk, _ := aes.NewCipher(key)
	ct := make([]byte, len(padded))
	cipher.NewCBCEncrypter(blk, iv).CryptBlocks(ct, padded)

	got, err := aesCBCDecryptPKCS7(key, iv, ct)
	if err != nil {
		t.Fatalf("decrypt error: %v", err)
	}
	if !bytes.Equal(got, plain) {
		t.Fatalf("got %q, want %q", got, plain)
	}
}

func makeMP4Box(typ string, payload []byte) []byte {
	out := make([]byte, 8+len(payload))
	binary.BigEndian.PutUint32(out[0:4], uint32(len(out)))
	copy(out[4:8], typ)
	copy(out[8:], payload)
	return out
}

func TestPatchMP4HEV1ToHVC1(t *testing.T) {
	hev1Entry := makeMP4Box("hev1", []byte("sample-entry-body"))
	mp4aEntry := makeMP4Box("mp4a", []byte("audio-body"))
	stsdPayload := make([]byte, 8)
	binary.BigEndian.PutUint32(stsdPayload[4:8], 2)
	stsdPayload = append(stsdPayload, hev1Entry...)
	stsdPayload = append(stsdPayload, mp4aEntry...)

	stsd := makeMP4Box("stsd", stsdPayload)
	stbl := makeMP4Box("stbl", stsd)
	minf := makeMP4Box("minf", stbl)
	mdia := makeMP4Box("mdia", minf)
	trak := makeMP4Box("trak", mdia)
	moov := makeMP4Box("moov", trak)
	// Put literal "hev1" inside mdat to confirm mdat is never modified.
	mdat := makeMP4Box("mdat", []byte("raw-video-bytes-hev1-keep-me"))
	ftyp := makeMP4Box("ftyp", []byte("isom\x00\x00\x02\x00"))

	mp4 := append(append(ftyp, moov...), mdat...)
	n := patchMP4HEV1ToHVC1(mp4)
	if n != 1 {
		t.Fatalf("patched = %d, want 1", n)
	}
	if !bytes.Contains(mp4, []byte("hvc1sample-entry-body")) {
		t.Fatal("expected stsd hev1 to be patched to hvc1")
	}
	if !bytes.Contains(mp4, []byte("raw-video-bytes-hev1-keep-me")) {
		t.Fatal("expected mdat payload containing hev1 to remain untouched")
	}
	// Truncated / malformed input must be safe.
	if got := patchMP4HEV1ToHVC1([]byte{0, 0, 0, 99, 'm', 'o', 'o', 'v'}); got != 0 {
		t.Fatalf("malformed input patched = %d, want 0", got)
	}
}
