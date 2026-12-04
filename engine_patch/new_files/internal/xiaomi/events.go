package xiaomi

import (
	"bytes"
	"crypto/aes"
	"crypto/cipher"
	"crypto/rand"
	"encoding/base64"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/AlexxIT/go2rtc/internal/api"
	"github.com/AlexxIT/go2rtc/pkg/xiaomi"
)

type cloudEventItem struct {
	FileID     string  `json:"file_id"`
	CreateTime int64   `json:"create_time"`
	Day        string  `json:"day"`
	TimeStr    string  `json:"time_str"`
	Duration   float64 `json:"duration"`
	EventType  string  `json:"event_type"`
	Label      string  `json:"label"`
	IsAlarm    bool    `json:"is_alarm"`
	ImgStoreID string  `json:"img_store_id"`
	ImgURL     string  `json:"img_url"`
	ClipURL    string  `json:"clip_url"`
}

type cloudSegEntry struct {
	URL       string
	Key       []byte
	IV        []byte
	Cookies   string
	UserID    string
	CreatedAt time.Time
	Decrypted []byte
}

var (
	eventSegMu   sync.Mutex
	eventSegMap  = make(map[string]*cloudSegEntry)
	eventSegKeys []string

	eventImgMu    sync.Mutex
	eventImgCache = make(map[string][]byte)
	eventImgOrder []string
)

const (
	maxCachedSegs       = 128
	maxCachedDecs       = 12
	maxCachedImgs       = 64
	maxXiaomiEventLimit = 50
	maxEventListPages   = 4
)

func refreshCloud(userID string) (*xiaomi.Cloud, error) {
	cloudsMu.Lock()
	delete(clouds, userID)
	cloudsMu.Unlock()
	return getCloud(userID)
}

// patchMP4HEV1ToHVC1 rewrites HEVC sample entry FourCC tags from "hev1" to "hvc1"
// strictly inside moov/trak/mdia/minf/stbl/stsd boxes without touching mdat payloads.
// Apple AVFoundation (iOS/iPadOS/macOS AVPlayer & Photos) requires "hvc1" for HEVC MP4s.
func patchMP4HEV1ToHVC1(data []byte) int {
	return patchMP4Boxes(data, 0, len(data), 0)
}

func patchMP4Boxes(buf []byte, start, end, depth int) int {
	if depth > 8 || end-start < 8 {
		return 0
	}
	patched := 0
	pos := start
	for pos+8 <= end {
		size := int64(binary.BigEndian.Uint32(buf[pos : pos+4]))
		hdr := 8
		if size == 1 {
			if pos+16 > end {
				break
			}
			size = int64(binary.BigEndian.Uint64(buf[pos+8 : pos+16]))
			hdr = 16
		} else if size == 0 {
			size = int64(end - pos)
		}
		if size < int64(hdr) || int64(pos)+size > int64(end) {
			break
		}
		boxEnd := pos + int(size)
		boxType := string(buf[pos+4 : pos+8])
		switch boxType {
		case "moov", "trak", "mdia", "minf", "stbl":
			patched += patchMP4Boxes(buf, pos+hdr, boxEnd, depth+1)
		case "stsd":
			// FullBox: 4-byte version/flags + 4-byte entry_count, followed by sample entry boxes.
			entryPos := pos + hdr + 8
			for entryPos+8 <= boxEnd {
				eSize := int64(binary.BigEndian.Uint32(buf[entryPos : entryPos+4]))
				eHdr := 8
				if eSize == 1 {
					if entryPos+16 > boxEnd {
						break
					}
					eSize = int64(binary.BigEndian.Uint64(buf[entryPos+8 : entryPos+16]))
					eHdr = 16
				} else if eSize == 0 {
					eSize = int64(boxEnd - entryPos)
				}
				if eSize < int64(eHdr) || int64(entryPos)+eSize > int64(boxEnd) {
					break
				}
				if string(buf[entryPos+4:entryPos+8]) == "hev1" {
					copy(buf[entryPos+4:entryPos+8], "hvc1")
					patched++
				}
				entryPos += int(eSize)
			}
		}
		pos = boxEnd
	}
	return patched
}

func smartCameraHost(region, sub string) string {
	r := strings.ToLower(strings.TrimSpace(region))
	if r != "" && r != "cn" {
		return "https://" + r + "." + sub + ".smartcamera.api.io.mi.com"
	}
	return "https://" + sub + ".smartcamera.api.io.mi.com"
}

func isDoorbellModel(model string) bool {
	m := strings.ToLower(model)
	return strings.Contains(m, ".cateye.") || strings.Contains(m, ".lock.") || strings.Contains(m, "doorbell")
}

func translateEventType(ev string) string {
	if ev == "" {
		return "门前动态"
	}
	tokenMap := map[string]string{
		"pass":         "有人经过",
		"stay":         "有人逗留",
		"ring":         "有人按铃",
		"doorbell":     "有人按铃",
		"bell":         "有人按铃",
		"call":         "有人呼叫",
		"peoplemotion": "有人出现",
		"people":       "有人出现",
		"person":       "有人出现",
		"human":        "有人出现",
		"face":         "人脸识别",
		"knownface":    "熟人来访",
		"stranger":     "陌生人",
		"objectmotion": "画面变动",
		"motion":       "画面变动",
		"package":      "快递动态",
		"delivery":     "快递动态",
		"pet":          "宠物出现",
		"babycry":      "宝宝哭声",
		"loudsound":    "异常声响",
		"tamper":       "强拆告警",
		"forceopen":    "门被撬动",
		"dooropen":     "门已打开",
		"doorclose":    "门已关闭",
	}
	parts := strings.FieldsFunc(ev, func(r rune) bool {
		return r == ':' || r == ',' || r == '|' || r == ' '
	})
	var labels []string
	seen := make(map[string]struct{}, len(parts))
	for _, p := range parts {
		low := strings.ToLower(strings.TrimSpace(p))
		if low == "" {
			continue
		}
		lbl, ok := tokenMap[low]
		if !ok {
			lbl = p
		}
		if _, dup := seen[lbl]; !dup {
			seen[lbl] = struct{}{}
			labels = append(labels, lbl)
		}
	}
	if len(labels) == 0 {
		return "门前动态"
	}
	return strings.Join(labels, " · ")
}

func aesCBCDecryptPKCS7(key, iv, ciphertext []byte) ([]byte, error) {
	if len(key) != 16 || len(iv) != 16 {
		return nil, fmt.Errorf("invalid aes key/iv len")
	}
	if len(ciphertext) == 0 || len(ciphertext)%aes.BlockSize != 0 {
		return nil, fmt.Errorf("invalid ciphertext len %d", len(ciphertext))
	}
	blk, err := aes.NewCipher(key)
	if err != nil {
		return nil, err
	}
	out := make([]byte, len(ciphertext))
	cipher.NewCBCDecrypter(blk, iv).CryptBlocks(out, ciphertext)
	pad := int(out[len(out)-1])
	if pad > 0 && pad <= aes.BlockSize && pad <= len(out) {
		valid := true
		for i := len(out) - pad; i < len(out); i++ {
			if int(out[i]) != pad {
				valid = false
				break
			}
		}
		if valid {
			out = out[:len(out)-pad]
		}
	}
	return out, nil
}

func apiCloudEvents(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	userID := strings.TrimSpace(q.Get("id"))
	region := strings.TrimSpace(q.Get("region"))
	did := strings.TrimSpace(q.Get("did"))
	model := strings.TrimSpace(q.Get("model"))
	if userID == "" || did == "" {
		http.Error(w, "missing id or did", http.StatusBadRequest)
		return
	}
	days := 7
	if d, err := strconv.Atoi(q.Get("days")); err == nil && d >= 1 && d <= 30 {
		days = d
	}
	limit := maxXiaomiEventLimit
	if l, err := strconv.Atoi(q.Get("limit")); err == nil && l >= 1 {
		if l > 200 {
			l = 200
		}
		limit = l
	}

	cloud, err := getCloud(userID)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadGateway)
		return
	}

	regUpper := strings.ToUpper(region)
	if regUpper == "" {
		regUpper = "CN"
	}
	nowMs := time.Now().UnixMilli()
	beginMs := nowMs - int64(days)*86400*1000
	doorbell := isDoorbellModel(model)

	type playUnit struct {
		FileID          string  `json:"fileId"`
		ImgStoreID      string  `json:"imgStoreId"`
		VideoStoreID    string  `json:"videoStoreId"`
		IsAlarm         bool    `json:"isAlarm"`
		CreateTime      int64   `json:"createTime"`
		Duration        float64 `json:"duration"`
		EventType       string  `json:"eventType"`
		EventTypeDetail []struct {
			Event      string `json:"event"`
			ImgStoreID string `json:"imgStoreId"`
		} `json:"eventTypeDetail"`
	}
	type eventListResp struct {
		Code        int    `json:"code"`
		Description string `json:"description"`
		Data        struct {
			ThirdPartPlayUnits []playUnit `json:"thirdPartPlayUnits"`
			NextTime           int64      `json:"nextTime"`
			IsContinue         bool       `json:"isContinue"`
		} `json:"data"`
	}

	fetchPage := func(isDoorBell bool, endMs int64, pageLimit int) (*eventListResp, error) {
		if pageLimit > maxXiaomiEventLimit {
			pageLimit = maxXiaomiEventLimit
		}
		if pageLimit < 1 {
			pageLimit = 1
		}
		ep := smartCameraHost(region, "business") + "/common/app/get/eventlist"
		payload, _ := json.Marshal(map[string]any{
			"did":       did,
			"model":     model,
			"doorBell":  isDoorBell,
			"eventType": "Default",
			"needMerge": true,
			"sortType":  "DESC",
			"region":    regUpper,
			"language":  "zh_CN",
			"beginTime": beginMs,
			"endTime":   endMs,
			"limit":     pageLimit,
		})
		res, rerr := cloud.SmartCameraGET(ep, string(payload))
		if rerr != nil {
			if strings.Contains(rerr.Error(), "401") {
				if refreshed, refErr := refreshCloud(userID); refErr == nil {
					cloud = refreshed
				}
			} else {
				cloud.CloseIdleConnections()
			}
			res, rerr = cloud.SmartCameraGET(ep, string(payload))
		}
		if rerr != nil {
			return nil, rerr
		}
		var parsed eventListResp
		if jerr := json.Unmarshal(res, &parsed); jerr != nil {
			return nil, fmt.Errorf("invalid eventlist json: %w", jerr)
		}
		if parsed.Code != 0 {
			return nil, fmt.Errorf("xiaomi eventlist error %d: %s", parsed.Code, parsed.Description)
		}
		return &parsed, nil
	}

	fetchAllPages := func(isDoorBell bool) ([]playUnit, error) {
		var collected []playUnit
		seen := make(map[string]struct{})
		curEnd := nowMs + 999
		for page := 0; page < maxEventListPages && len(collected) < limit; page++ {
			need := limit - len(collected)
			if need > maxXiaomiEventLimit {
				need = maxXiaomiEventLimit
			}
			resp, ferr := fetchPage(isDoorBell, curEnd, need)
			if ferr != nil {
				if page == 0 {
					return nil, ferr
				}
				break
			}
			added := 0
			for _, u := range resp.Data.ThirdPartPlayUnits {
				if u.FileID == "" {
					continue
				}
				if _, dup := seen[u.FileID]; dup {
					continue
				}
				seen[u.FileID] = struct{}{}
				collected = append(collected, u)
				added++
			}
			if !resp.Data.IsContinue || added == 0 || resp.Data.NextTime <= beginMs || resp.Data.NextTime >= curEnd {
				break
			}
			curEnd = resp.Data.NextTime - 1
		}
		return collected, nil
	}

	units, err := fetchAllPages(doorbell)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadGateway)
		return
	}
	if len(units) == 0 && !doorbell {
		if units2, err2 := fetchAllPages(true); err2 == nil && len(units2) > 0 {
			units = units2
		}
	}

	items := make([]cloudEventItem, 0, len(units))
	daySet := make(map[string]struct{})
	for _, u := range units {
		if u.FileID == "" {
			continue
		}
		imgSto := u.ImgStoreID
		if imgSto == "" && len(u.EventTypeDetail) > 0 {
			imgSto = u.EventTypeDetail[0].ImgStoreID
		}
		evType := u.EventType
		if evType == "" && len(u.EventTypeDetail) > 0 {
			evType = u.EventTypeDetail[0].Event
		}
		tm := time.UnixMilli(u.CreateTime)
		dayStr := tm.Format("2006-01-02")
		daySet[dayStr] = struct{}{}

		imgQ := url.Values{
			"id":     {userID},
			"region": {region},
			"did":    {did},
			"fileId": {u.FileID},
			"stoId":  {imgSto},
		}
		isAlarmVal := "0"
		if u.IsAlarm {
			isAlarmVal = "1"
		}
		clipQ := url.Values{
			"id":      {userID},
			"region":  {region},
			"did":     {did},
			"model":   {model},
			"fileId":  {u.FileID},
			"isAlarm": {isAlarmVal},
		}
		imgURL := ""
		if imgSto != "" {
			imgURL = "/api/xiaomi/events/img?" + imgQ.Encode()
		}
		items = append(items, cloudEventItem{
			FileID:     u.FileID,
			CreateTime: u.CreateTime,
			Day:        dayStr,
			TimeStr:    tm.Format("15:04:05"),
			Duration:   u.Duration,
			EventType:  evType,
			Label:      translateEventType(evType),
			IsAlarm:    u.IsAlarm,
			ImgStoreID: imgSto,
			ImgURL:     imgURL,
			ClipURL:    "/api/xiaomi/events/clip?" + clipQ.Encode(),
		})
	}

	dayList := make([]string, 0, len(daySet))
	for d := range daySet {
		dayList = append(dayList, d)
	}
	sort.Sort(sort.Reverse(sort.StringSlice(dayList)))

	api.ResponseJSON(w, map[string]any{
		"did":    did,
		"model":  model,
		"days":   dayList,
		"events": items,
	})
}

func apiCloudEventImg(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	userID := strings.TrimSpace(q.Get("id"))
	region := strings.TrimSpace(q.Get("region"))
	did := strings.TrimSpace(q.Get("did"))
	fileID := strings.TrimSpace(q.Get("fileId"))
	stoID := strings.TrimSpace(q.Get("stoId"))
	if userID == "" || did == "" || fileID == "" || stoID == "" {
		http.Error(w, "missing params", http.StatusBadRequest)
		return
	}

	cacheKey := did + ":" + fileID + ":" + stoID
	eventImgMu.Lock()
	if cached, ok := eventImgCache[cacheKey]; ok {
		eventImgMu.Unlock()
		w.Header().Set("Content-Type", "image/jpeg")
		w.Header().Set("Cache-Control", "private, max-age=3600")
		_, _ = w.Write(cached)
		return
	}
	eventImgMu.Unlock()

	cloud, err := getCloud(userID)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadGateway)
		return
	}

	iv := make([]byte, 16)
	_, _ = rand.Read(iv)
	ep := smartCameraHost(region, "processor") + "/miot/camera/app/v1/img"
	payload, _ := json.Marshal(map[string]any{
		"did":       did,
		"fileId":    fileID,
		"stoId":     stoID,
		"segmentIv": base64.StdEncoding.EncodeToString(iv),
	})
	signedURL, _, err := cloud.SmartCameraSignedURL(ep, string(payload), true)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}

	req, err := http.NewRequest("GET", signedURL, nil)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	req.Header.Set("Cookie", cloud.Cookies())

	res, err := cloud.HTTPClient().Do(req)
	if err != nil {
		cloud.CloseIdleConnections()
		res, err = cloud.HTTPClient().Do(req)
		if err != nil {
			http.Error(w, err.Error(), http.StatusBadGateway)
			return
		}
	}
	defer res.Body.Close()

	raw, err := io.ReadAll(res.Body)
	if err != nil || res.StatusCode != http.StatusOK || len(raw) < 16 {
		http.Error(w, "thumbnail fetch failed", http.StatusBadGateway)
		return
	}

	jpg := raw
	if !(len(raw) >= 2 && raw[0] == 0xFF && raw[1] == 0xD8) {
		dec, derr := aesCBCDecryptPKCS7(cloud.Ssecurity(), iv, raw)
		if derr != nil {
			http.Error(w, "thumbnail decrypt failed", http.StatusBadGateway)
			return
		}
		jpg = dec
	}

	eventImgMu.Lock()
	if _, exists := eventImgCache[cacheKey]; !exists {
		if len(eventImgOrder) >= maxCachedImgs {
			evict := eventImgOrder[0]
			eventImgOrder = eventImgOrder[1:]
			delete(eventImgCache, evict)
		}
		eventImgOrder = append(eventImgOrder, cacheKey)
		eventImgCache[cacheKey] = jpg
	}
	eventImgMu.Unlock()

	w.Header().Set("Content-Type", "image/jpeg")
	w.Header().Set("Cache-Control", "private, max-age=3600")
	_, _ = w.Write(jpg)
}

var (
	m3u8KeyRe = regexp.MustCompile(`URI="([^"]+)"(?:.*IV=0x([0-9A-Fa-f]+))?`)
	m3u8InfRe = regexp.MustCompile(`#EXTINF:([0-9.]+)`)
)

func registerEventSegment(entry *cloudSegEntry) string {
	var raw [12]byte
	_, _ = rand.Read(raw[:])
	tok := hex.EncodeToString(raw[:])

	eventSegMu.Lock()
	defer eventSegMu.Unlock()
	for len(eventSegKeys) >= maxCachedSegs {
		old := eventSegKeys[0]
		eventSegKeys = eventSegKeys[1:]
		delete(eventSegMap, old)
	}
	eventSegKeys = append(eventSegKeys, tok)
	eventSegMap[tok] = entry
	return tok
}

func apiCloudEventClip(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	userID := strings.TrimSpace(q.Get("id"))
	region := strings.TrimSpace(q.Get("region"))
	did := strings.TrimSpace(q.Get("did"))
	model := strings.TrimSpace(q.Get("model"))
	fileID := strings.TrimSpace(q.Get("fileId"))
	isAlarm := q.Get("isAlarm") != "0" && strings.ToLower(q.Get("isAlarm")) != "false"
	codec := strings.TrimSpace(q.Get("codec"))
	if codec == "" {
		codec = "H265"
	}
	if userID == "" || did == "" || fileID == "" {
		http.Error(w, "missing params", http.StatusBadRequest)
		return
	}

	cloud, err := getCloud(userID)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadGateway)
		return
	}

	ep := smartCameraHost(region, "business") + "/common/app/m3u8"
	payload, _ := json.Marshal(map[string]any{
		"did":        did,
		"model":      model,
		"fileId":     fileID,
		"isAlarm":    isAlarm,
		"videoCodec": codec,
	})
	signedURL, _, err := cloud.SmartCameraSignedURL(ep, string(payload), true)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}

	req, err := http.NewRequest("GET", signedURL, nil)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	req.Header.Set("Cookie", cloud.Cookies())

	res, err := cloud.HTTPClient().Do(req)
	if err != nil {
		cloud.CloseIdleConnections()
		res, err = cloud.HTTPClient().Do(req)
		if err != nil {
			http.Error(w, err.Error(), http.StatusBadGateway)
			return
		}
	}
	defer res.Body.Close()

	body, err := io.ReadAll(res.Body)
	if err != nil || res.StatusCode != http.StatusOK {
		http.Error(w, "m3u8 fetch failed", http.StatusBadGateway)
		return
	}

	type segResp struct {
		URL      string  `json:"url"`
		Duration float64 `json:"duration"`
	}

	var curKey []byte
	var curIV []byte
	var curDur float64
	var totalDur float64
	var segs []segResp
	keyCache := make(map[string][]byte)

	lines := strings.Split(string(body), "\n")
	for _, rawLine := range lines {
		line := strings.TrimSpace(rawLine)
		if line == "" {
			continue
		}
		if strings.HasPrefix(line, "#EXT-X-KEY:") {
			m := m3u8KeyRe.FindStringSubmatch(line)
			if len(m) >= 2 {
				keyURI := m[1]
				if len(m) >= 3 && m[2] != "" {
					curIV, _ = hex.DecodeString(m[2])
				}
				if kb, ok := keyCache[keyURI]; ok {
					curKey = kb
				} else {
					kr, _ := http.NewRequest("GET", keyURI, nil)
					kr.Header.Set("Cookie", cloud.Cookies())
					if kres, kerr := cloud.HTTPClient().Do(kr); kerr == nil {
						kb, _ := io.ReadAll(kres.Body)
						kres.Body.Close()
						if len(kb) == 16 {
							keyCache[keyURI] = kb
							curKey = kb
						}
					}
				}
			}
			continue
		}
		if strings.HasPrefix(line, "#EXTINF:") {
			if m := m3u8InfRe.FindStringSubmatch(line); len(m) == 2 {
				curDur, _ = strconv.ParseFloat(m[1], 64)
			}
			continue
		}
		if strings.HasPrefix(line, "https://") || strings.HasPrefix(line, "http://") {
			tok := registerEventSegment(&cloudSegEntry{
				URL:       line,
				Key:       append([]byte(nil), curKey...),
				IV:        append([]byte(nil), curIV...),
				Cookies:   cloud.Cookies(),
				UserID:    userID,
				CreatedAt: time.Now(),
			})
			segs = append(segs, segResp{
				URL:      "/api/xiaomi/events/seg?tok=" + tok,
				Duration: curDur,
			})
			totalDur += curDur
			curDur = 0
		}
	}

	if len(segs) == 0 {
		http.Error(w, "no video segments in playlist", http.StatusNotFound)
		return
	}

	api.ResponseJSON(w, map[string]any{
		"file_id":  fileID,
		"duration": totalDur,
		"segments": segs,
	})
}

func apiCloudEventM3U8(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	userID := strings.TrimSpace(q.Get("id"))
	region := strings.TrimSpace(q.Get("region"))
	did := strings.TrimSpace(q.Get("did"))
	model := strings.TrimSpace(q.Get("model"))
	fileID := strings.TrimSpace(q.Get("fileId"))
	isAlarm := q.Get("isAlarm") != "0" && strings.ToLower(q.Get("isAlarm")) != "false"
	codec := strings.TrimSpace(q.Get("codec"))
	if codec == "" {
		codec = "H265"
	}
	if userID == "" || did == "" || fileID == "" {
		http.Error(w, "missing params", http.StatusBadRequest)
		return
	}

	cloud, err := getCloud(userID)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadGateway)
		return
	}

	ep := smartCameraHost(region, "business") + "/common/app/m3u8"
	payload, _ := json.Marshal(map[string]any{
		"did":        did,
		"model":      model,
		"fileId":     fileID,
		"isAlarm":    isAlarm,
		"videoCodec": codec,
	})
	signedURL, _, err := cloud.SmartCameraSignedURL(ep, string(payload), true)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}

	req, err := http.NewRequest("GET", signedURL, nil)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	req.Header.Set("Cookie", cloud.Cookies())

	res, err := cloud.HTTPClient().Do(req)
	if err != nil {
		cloud.CloseIdleConnections()
		res, err = cloud.HTTPClient().Do(req)
		if err != nil {
			http.Error(w, err.Error(), http.StatusBadGateway)
			return
		}
	}
	defer res.Body.Close()

	body, err := io.ReadAll(res.Body)
	if err != nil || res.StatusCode != http.StatusOK {
		http.Error(w, "m3u8 fetch failed", http.StatusBadGateway)
		return
	}

	host := r.Host
	if host == "" {
		host = "127.0.0.1:1984"
	}

	var curKey []byte
	var curIV []byte
	keyCache := make(map[string][]byte)
	var out strings.Builder
	segCount := 0

	for _, rawLine := range strings.Split(string(body), "\n") {
		line := strings.TrimSpace(rawLine)
		if line == "" {
			continue
		}
		if strings.HasPrefix(line, "#EXT-X-KEY:") {
			m := m3u8KeyRe.FindStringSubmatch(line)
			if len(m) >= 2 {
				keyURI := m[1]
				if len(m) >= 3 && m[2] != "" {
					curIV, _ = hex.DecodeString(m[2])
				}
				if kb, ok := keyCache[keyURI]; ok {
					curKey = kb
				} else {
					kr, _ := http.NewRequest("GET", keyURI, nil)
					kr.Header.Set("Cookie", cloud.Cookies())
					if kres, kerr := cloud.HTTPClient().Do(kr); kerr == nil {
						kb, _ := io.ReadAll(kres.Body)
						kres.Body.Close()
						if len(kb) == 16 {
							keyCache[keyURI] = kb
							curKey = kb
						}
					}
				}
			}
			// Omit EXT-X-KEY because /api/xiaomi/events/seg decrypts server-side to clean MP4.
			continue
		}
		if strings.HasPrefix(line, "https://") || strings.HasPrefix(line, "http://") {
			tok := registerEventSegment(&cloudSegEntry{
				URL:       line,
				Key:       append([]byte(nil), curKey...),
				IV:        append([]byte(nil), curIV...),
				Cookies:   cloud.Cookies(),
				UserID:    userID,
				CreatedAt: time.Now(),
			})
			out.WriteString("http://")
			out.WriteString(host)
			out.WriteString("/api/xiaomi/events/seg?tok=")
			out.WriteString(tok)
			out.WriteString("&ext=.mp4\n")
			segCount++
			continue
		}
		out.WriteString(line)
		out.WriteByte('\n')
	}

	if segCount == 0 {
		http.Error(w, "no video segments in playlist", http.StatusNotFound)
		return
	}

	w.Header().Set("Content-Type", "application/vnd.apple.mpegurl")
	_, _ = w.Write([]byte(out.String()))
}

func apiCloudEventSeg(w http.ResponseWriter, r *http.Request) {
	tok := strings.TrimSpace(r.URL.Query().Get("tok"))
	if tok == "" {
		http.Error(w, "missing tok", http.StatusBadRequest)
		return
	}

	eventSegMu.Lock()
	entry, ok := eventSegMap[tok]
	var cached []byte
	if ok {
		cached = entry.Decrypted
	}
	eventSegMu.Unlock()

	if !ok {
		http.Error(w, "segment expired", http.StatusNotFound)
		return
	}

	if len(cached) == 0 {
		cloud, err := getCloud(entry.UserID)
		if err != nil {
			http.Error(w, err.Error(), http.StatusBadGateway)
			return
		}
		req, err := http.NewRequest("GET", entry.URL, nil)
		if err != nil {
			http.Error(w, err.Error(), http.StatusInternalServerError)
			return
		}
		req.Header.Set("Cookie", entry.Cookies)
		res, err := cloud.HTTPClient().Do(req)
		if err != nil {
			cloud.CloseIdleConnections()
			res, err = cloud.HTTPClient().Do(req)
			if err != nil {
				http.Error(w, err.Error(), http.StatusBadGateway)
				return
			}
		}
		raw, rerr := io.ReadAll(res.Body)
		res.Body.Close()
		if rerr != nil || res.StatusCode != http.StatusOK || len(raw) == 0 {
			http.Error(w, "segment download failed", http.StatusBadGateway)
			return
		}

		data := raw
		if len(entry.Key) == 16 && len(entry.IV) == 16 && len(raw)%aes.BlockSize == 0 {
			if !(len(raw) >= 8 && string(raw[4:8]) == "ftyp") {
				dec, derr := aesCBCDecryptPKCS7(entry.Key, entry.IV, raw)
				if derr != nil {
					http.Error(w, "segment decrypt failed", http.StatusBadGateway)
					return
				}
				data = dec
			}
		}
		// Rewrite HEVC sample entry FourCC "hev1" -> "hvc1" in stsd so Apple AVPlayer/Photos play it natively.
		patchMP4HEV1ToHVC1(data)

		// Bound memory by keeping decrypted bytes on at most maxCachedDecs recent segments.
		eventSegMu.Lock()
		decCount := 0
		for _, k := range eventSegKeys {
			if e := eventSegMap[k]; e != nil && len(e.Decrypted) > 0 {
				decCount++
			}
		}
		if decCount >= maxCachedDecs {
			for _, k := range eventSegKeys {
				if e := eventSegMap[k]; e != nil && len(e.Decrypted) > 0 {
					e.Decrypted = nil
					decCount--
					if decCount < maxCachedDecs {
						break
					}
				}
			}
		}
		entry.Decrypted = data
		cached = data
		eventSegMu.Unlock()
	}

	w.Header().Set("Content-Type", "video/mp4")
	http.ServeContent(w, r, "clip.mp4", entry.CreatedAt, bytes.NewReader(cached))
}
