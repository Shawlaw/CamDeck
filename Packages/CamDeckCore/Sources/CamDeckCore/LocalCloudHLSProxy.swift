import Darwin
import Foundation

/// Tiny 127.0.0.1 HTTP HLS proxy so AVPlayer on macOS/iOS can play Xiaomi Cloud's extensionless AES-128 HLS clips
/// (AVPlayer does not support file:// .m3u8 playlists).
final class LocalCloudHLSProxy: @unchecked Sendable {
    private var listenFD: Int32 = -1
    private(set) var port: UInt16 = 0
    private var routes: [String: URL] = [:]
    private var playlistData = Data()
    private let queue = DispatchQueue(label: "com.camdeck.core.hlsproxy", qos: .userInitiated)
    private var stopped = false

    var playlistURL: URL? {
        port > 0 ? URL(string: "http://127.0.0.1:\(port)/playlist.m3u8") : nil
    }

    init?(m3u8Text: String) {
        let fd = Darwin.socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { return nil }
        var one: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, socklen_t(MemoryLayout<Int32>.size))
        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = 0
        addr.sin_addr.s_addr = inet_addr("127.0.0.1")

        let bindOK = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                Darwin.bind(fd, sa, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        guard bindOK == 0, Darwin.listen(fd, 16) == 0 else {
            Darwin.close(fd)
            return nil
        }

        var bound = sockaddr_in()
        var boundLen = socklen_t(MemoryLayout<sockaddr_in>.size)
        let nameOK = withUnsafeMutablePointer(to: &bound) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                Darwin.getsockname(fd, sa, &boundLen)
            }
        }
        guard nameOK == 0 else {
            Darwin.close(fd)
            return nil
        }

        self.listenFD = fd
        self.port = UInt16(bigEndian: bound.sin_port)

        // Rewrite #EXT-X-KEY URIs and extensionless segment URLs into local http://127.0.0.1:<port>/...
        var keyIdx = 0
        var segIdx = 0
        var outLines: [String] = []
        let keyRegex = try? NSRegularExpression(pattern: #"URI="([^"]+)""#)
        for rawLine in m3u8Text.components(separatedBy: .newlines) {
            let trimmed = rawLine.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.hasPrefix("#EXT-X-KEY:"), let regex = keyRegex {
                let ns = rawLine as NSString
                let range = NSRange(location: 0, length: ns.length)
                if let match = regex.firstMatch(in: rawLine, range: range), match.numberOfRanges >= 2 {
                    let origURI = ns.substring(with: match.range(at: 1))
                    if let target = URL(string: origURI) {
                        let k = "/key_\(keyIdx).key"
                        keyIdx += 1
                        routes[k] = target
                        let replaced = regex.stringByReplacingMatches(
                            in: rawLine,
                            range: range,
                            withTemplate: "URI=\"http://127.0.0.1:\(self.port)\(k)\""
                        )
                        outLines.append(replaced)
                        continue
                    }
                }
                outLines.append(rawLine)
            } else if trimmed.hasPrefix("http://") || trimmed.hasPrefix("https://"), let target = URL(string: trimmed) {
                let k = "/seg_\(segIdx).mp4"
                segIdx += 1
                routes[k] = target
                outLines.append("http://127.0.0.1:\(self.port)\(k)")
            } else {
                outLines.append(rawLine)
            }
        }
        self.playlistData = Data(outLines.joined(separator: "\n").utf8)

        queue.async { [weak self] in
            self?.acceptLoop()
        }
    }

    func stop() {
        stopped = true
        if listenFD >= 0 {
            let fd = listenFD
            listenFD = -1
            Darwin.shutdown(fd, SHUT_RDWR)
            Darwin.close(fd)
        }
    }

    deinit { stop() }

    private func acceptLoop() {
        while !stopped && listenFD >= 0 {
            var cliAddr = sockaddr_in()
            var cliLen = socklen_t(MemoryLayout<sockaddr_in>.size)
            let cfd = withUnsafeMutablePointer(to: &cliAddr) { ptr in
                ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                    Darwin.accept(listenFD, sa, &cliLen)
                }
            }
            if cfd < 0 { break }
            DispatchQueue.global(qos: .userInitiated).async { [weak self] in
                self?.handleClient(cfd)
            }
        }
    }

    private func handleClient(_ fd: Int32) {
        defer { Darwin.close(fd) }
        var one: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))
        var tv = timeval(tv_sec: 5, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))

        // Buffer until the complete HTTP request header (\r\n\r\n) arrives, bounded at 16 KiB.
        let headerSep = Data([0x0D, 0x0A, 0x0D, 0x0A])
        let maxHeaderBytes = 16 * 1024
        var reqBuf = Data()
        var tmp = [UInt8](repeating: 0, count: 4096)
        while reqBuf.range(of: headerSep) == nil && reqBuf.count < maxHeaderBytes {
            let n = Darwin.recv(fd, &tmp, min(tmp.count, maxHeaderBytes - reqBuf.count), 0)
            if n <= 0 { break }
            reqBuf.append(contentsOf: tmp[0..<n])
        }
        guard reqBuf.range(of: headerSep) != nil else { return }
        let reqText = String(decoding: reqBuf, as: UTF8.self)
        guard let firstLine = reqText.components(separatedBy: "\r\n").first else { return }
        let parts = firstLine.split(separator: " ")
        guard parts.count >= 2 else { return }
        let path = String(parts[1]).components(separatedBy: "?").first ?? "/"

        if path == "/playlist.m3u8" {
            sendHTTP(fd, status: "200 OK", contentType: "application/vnd.apple.mpegurl", body: playlistData)
            return
        }
        guard let upstream = routes[path] else {
            sendHTTP(fd, status: "404 Not Found", contentType: "text/plain", body: Data("Not Found".utf8))
            return
        }
        let sem = DispatchSemaphore(value: 0)
        var fetched: Data?
        var req = URLRequest(url: upstream, timeoutInterval: 15)
        req.setValue("Mozilla/5.0", forHTTPHeaderField: "User-Agent")
        URLSession.shared.dataTask(with: req) { data, resp, _ in
            if let http = resp as? HTTPURLResponse, (200..<300).contains(http.statusCode) {
                fetched = data
            }
            sem.signal()
        }.resume()
        _ = sem.wait(timeout: .now() + 15)

        if let body = fetched {
            let ctype = path.hasSuffix(".mp4") ? "video/mp4" : "application/octet-stream"
            sendHTTP(fd, status: "200 OK", contentType: ctype, body: body)
        } else {
            sendHTTP(fd, status: "502 Bad Gateway", contentType: "text/plain", body: Data("Bad Gateway".utf8))
        }
    }

    private func sendHTTP(_ fd: Int32, status: String, contentType: String, body: Data) {
        let hdr = "HTTP/1.1 \(status)\r\nContent-Type: \(contentType)\r\nContent-Length: \(body.count)\r\nConnection: close\r\n\r\n"
        var out = Data(hdr.utf8)
        out.append(body)
        out.withUnsafeBytes { raw in
            guard let base = raw.baseAddress else { return }
            var sent = 0
            while sent < out.count {
                let n = Darwin.send(fd, base.advanced(by: sent), out.count - sent, 0)
                if n <= 0 { break }
                sent += n
            }
        }
    }
}
