# syntax=docker/dockerfile:1.7
# Multi-arch CamDeck NAS Docker image (linux/amd64 & linux/arm64)
# Runs customized go2rtc (Xiaomi MISS/CS2/TUTK P2P + dual-lens + smooth 4x/16x PLL)
# behind CamDeck's authenticated Web UI & RTSP relay server.

FROM --platform=$BUILDPLATFORM golang:1.26-bookworm AS go2rtc-builder

ARG TARGETOS=linux
ARG TARGETARCH
ARG GOPROXY=https://proxy.golang.org,direct
ARG GO2RTC_REPO=https://github.com/AlexxIT/go2rtc.git

ENV GOPROXY=${GOPROXY} \
    CGO_ENABLED=0

WORKDIR /src
COPY engine_patch/BASE_COMMIT engine_patch/go2rtc_camdeck.patch /src/engine_patch/
COPY engine_patch/new_files /src/engine_patch/new_files

RUN set -eux; \
    BASE_COMMIT="$(tr -d '\r\n' < /src/engine_patch/BASE_COMMIT)"; \
    git clone --filter=blob:none --no-checkout "${GO2RTC_REPO}" /src/go2rtc; \
    cd /src/go2rtc; \
    git checkout "${BASE_COMMIT}"; \
    git apply --whitespace=nowarn /src/engine_patch/go2rtc_camdeck.patch; \
    cp -a /src/engine_patch/new_files/. /src/go2rtc/; \
    GOOS="${TARGETOS}" GOARCH="${TARGETARCH}" go build -trimpath -ldflags="-s -w" -o /out/go2rtc .; \
    chmod 0755 /out/go2rtc


FROM python:3.12-slim-bookworm AS runtime

LABEL org.opencontainers.image.title="CamDeck" \
      org.opencontainers.image.description="Lightweight multi-camera viewer, SD playback & RTSP bridge for Xiaomi / Chuangmi / IMILAB cameras on NAS" \
      org.opencontainers.image.source="https://github.com/lovemelong1/CamDeck" \
      org.opencontainers.image.licenses="MIT"

RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends \
      ca-certificates \
      ffmpeg \
      tini \
      tzdata; \
    rm -rf /var/lib/apt/lists/*; \
    mkdir -p /app/bin /data/snapshots /data/recordings /data/logs

WORKDIR /app
COPY --from=go2rtc-builder /out/go2rtc /app/bin/go2rtc
COPY server.py micloud.py device_profiles.json /app/
COPY static /app/static

ENV CAMDECK_DOCKER=1 \
    CAMDECK_DATA_DIR=/data \
    CAMDECK_NO_ENGINE_DOWNLOAD=1 \
    CAMDECK_HOST=0.0.0.0 \
    CAMDECK_PORT=8787 \
    CAMDECK_RTSP_PORT=8554 \
    CAMDECK_WEBRTC_PORT=8555 \
    CAMDECK_GO2RTC_PORT=1984 \
    PYTHONUNBUFFERED=1 \
    PYTHONDONTWRITEBYTECODE=1 \
    TZ=Asia/Shanghai

VOLUME ["/data"]

# 8787/tcp: Web UI + same-origin /go2rtc WebSocket/MSE/HLS media proxy
# 8554/tcp: Standard RTSP server (for Home Assistant / Frigate / NVR / VLC)
# 8555/tcp+udp: WebRTC ICE media transport
EXPOSE 8787/tcp 8554/tcp 8555/tcp 8555/udp

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
  CMD python3 -c "import os,urllib.request,sys; p=os.environ.get('CAMDECK_PORT','8787'); sys.exit(0 if urllib.request.urlopen(f'http://127.0.0.1:{p}/api/health',timeout=3).status==200 else 1)"

ENTRYPOINT ["/usr/bin/tini", "--", "python3", "-u", "/app/server.py"]
CMD ["--no-browser"]
