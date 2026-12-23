import AppKit
import ApplicationServices
import AVFoundation
import CoreGraphics
import Foundation
import WebKit

// MARK: - Pure Helpers (self-tested via --self-test)

func wsVoiceURL(from baseURL: String) -> URL? {
    var trimmed = baseURL.trimmingCharacters(in: .whitespacesAndNewlines)
    while trimmed.hasSuffix("/") {
        trimmed.removeLast()
    }
    if trimmed.hasPrefix("https://") {
        trimmed = "wss://" + trimmed.dropFirst("https://".count)
    } else if trimmed.hasPrefix("http://") {
        trimmed = "ws://" + trimmed.dropFirst("http://".count)
    } else if !trimmed.hasPrefix("ws://") && !trimmed.hasPrefix("wss://") {
        return nil
    }
    return URL(string: trimmed + "/voice/stream")
}

struct FnTapTracker {
    var fnDown = false
    var cancelled = false
    var downAt: TimeInterval?
    var maxTapDuration: TimeInterval = 0.6

    mutating func onKeyDown() {
        if fnDown {
            cancelled = true
        }
    }

    mutating func onFlagsChanged(hasFn: Bool, hasOtherMod: Bool, now: TimeInterval) -> Bool {
        if hasFn && !fnDown {
            fnDown = true
            cancelled = hasOtherMod
            downAt = now
            return false
        }
        if hasFn && hasOtherMod {
            cancelled = true
            return false
        }
        if !hasFn && fnDown {
            let duration = now - (downAt ?? now)
            let ok = !cancelled && !hasOtherMod && duration < maxTapDuration
            fnDown = false
            cancelled = false
            downAt = nil
            return ok
        }
        return false
    }
}

func pcmInt16LEToFloat32(_ data: Data) -> [Float] {
    let sampleCount = data.count / 2
    guard sampleCount > 0 else { return [] }
    var out = [Float](repeating: 0, count: sampleCount)
    data.withUnsafeBytes { raw in
        for i in 0..<sampleCount {
            let lo = UInt16(raw[i * 2])
            let hi = UInt16(raw[i * 2 + 1]) << 8
            let sample = Int16(bitPattern: lo | hi)
            out[i] = Float(sample) / 32768.0
        }
    }
    return out
}

func runSelfTests() -> Int32 {
    func expect(_ cond: Bool, _ msg: String) -> Bool {
        if !cond {
            fputs("FAIL: \(msg)\n", stderr)
            return false
        }
        return true
    }

    var ok = true
    ok = expect(wsVoiceURL(from: "http://127.0.0.1:9123")?.absoluteString == "ws://127.0.0.1:9123/voice/stream", "wsVoiceURL http") && ok
    ok = expect(wsVoiceURL(from: "https://example.com/")?.absoluteString == "wss://example.com/voice/stream", "wsVoiceURL https trailing slash") && ok
    ok = expect(wsVoiceURL(from: "http://localhost:9123///")?.absoluteString == "ws://localhost:9123/voice/stream", "wsVoiceURL multiple trailing slashes") && ok
    ok = expect(wsVoiceURL(from: "ftp://bad") == nil, "wsVoiceURL rejects invalid scheme") && ok

    // Standalone quick Fn tap fires on release
    var t1 = FnTapTracker()
    ok = expect(!t1.onFlagsChanged(hasFn: true, hasOtherMod: false, now: 1.0), "Fn press does not fire") && ok
    ok = expect(t1.onFlagsChanged(hasFn: false, hasOtherMod: false, now: 1.15), "Standalone Fn tap fires") && ok

    // Fn + keyDown cancels
    var t2 = FnTapTracker()
    ok = expect(!t2.onFlagsChanged(hasFn: true, hasOtherMod: false, now: 2.0), "Fn+key press") && ok
    t2.onKeyDown()
    ok = expect(!t2.onFlagsChanged(hasFn: false, hasOtherMod: false, now: 2.1), "Fn+key release does not fire") && ok

    // Fn + other modifier cancels
    var t3 = FnTapTracker()
    ok = expect(!t3.onFlagsChanged(hasFn: true, hasOtherMod: false, now: 3.0), "Fn+mod press") && ok
    ok = expect(!t3.onFlagsChanged(hasFn: true, hasOtherMod: true, now: 3.05), "Fn+mod down") && ok
    ok = expect(!t3.onFlagsChanged(hasFn: false, hasOtherMod: false, now: 3.15), "Fn+mod release does not fire") && ok

    // Long hold >= 0.6s cancels
    var t4 = FnTapTracker()
    ok = expect(!t4.onFlagsChanged(hasFn: true, hasOtherMod: false, now: 4.0), "Fn long press") && ok
    ok = expect(!t4.onFlagsChanged(hasFn: false, hasOtherMod: false, now: 4.65), "Fn long hold does not fire") && ok

    // Int16LE -> Float32 conversion
    let samples: [Int16] = [0, 32767, -32768]
    var pcm = Data()
    for s in samples {
        var le = s.littleEndian
        withUnsafeBytes(of: &le) { pcm.append(contentsOf: $0) }
    }
    let floats = pcmInt16LEToFloat32(pcm)
    ok = expect(floats.count == 3, "pcm count == 3") && ok
    ok = expect(floats[0] == 0.0, "pcm[0] == 0.0") && ok
    ok = expect(abs(floats[1] - (32767.0 / 32768.0)) < 1e-6, "pcm[1] == 32767/32768") && ok
    ok = expect(floats[2] == -1.0, "pcm[2] == -1.0") && ok

    if ok {
        print("self-test ok: wsVoiceURL, FnTapTracker, pcmInt16LEToFloat32")
        return 0
    }
    return 1
}

// MARK: - Config

struct AppConfig {
    let baseURL: String
    let token: String

    static func fromEnv() -> AppConfig {
        var url = ProcessInfo.processInfo.environment["MAYPHUS_URL"] ?? "http://127.0.0.1:9123"
        url = url.trimmingCharacters(in: .whitespacesAndNewlines)
        while url.hasSuffix("/") {
            url.removeLast()
        }
        let token = (ProcessInfo.processInfo.environment["MAYPHUS_TOKEN"] ?? "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        return AppConfig(baseURL: url, token: token)
    }
}

func jsonStringLiteral(_ value: String) -> String {
    guard let data = try? JSONSerialization.data(withJSONObject: [value]),
          let arr = String(data: data, encoding: .utf8),
          arr.count >= 2 else {
        return "\"\""
    }
    return String(arr.dropFirst().dropLast())
}

// MARK: - Fullscreen A2UI Display Overlay

final class FullscreenWindow: NSWindow {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { true }
}

final class DisplayOverlay: NSObject, WKScriptMessageHandler {
    private let config: AppConfig
    private let window: FullscreenWindow
    private let webView: WKWebView
    private var sseTask: Task<Void, Never>?
    private(set) var isVisible = false
    var onVisibilityChange: ((Bool) -> Void)?

    init(config: AppConfig) {
        self.config = config
        let frame = NSScreen.main?.frame ?? NSScreen.screens.first?.frame ?? NSRect(x: 0, y: 0, width: 1280, height: 800)
        self.window = FullscreenWindow(
            contentRect: frame,
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        let webConfig = WKWebViewConfiguration()
        self.webView = WKWebView(frame: NSRect(origin: .zero, size: frame.size), configuration: webConfig)
        super.init()

        window.backgroundColor = .black
        window.isOpaque = true
        window.hasShadow = false
        window.level = NSWindow.Level(rawValue: Int(CGWindowLevelForKey(.statusWindow)) + 1)
        window.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary, .ignoresCycle]
        window.orderOut(nil)

        let contentController = webConfig.userContentController
        contentController.add(self, name: "mayphusDisplay")

        if !config.token.isEmpty {
            let tokJS = "try{localStorage.setItem('mayphus_token',\(jsonStringLiteral(config.token)));}catch(e){}"
            contentController.addUserScript(
                WKUserScript(source: tokJS, injectionTime: .atDocumentStart, forMainFrameOnly: true)
            )
        }

        let overlayJS = """
        (function () {
          var corner = document.getElementById('corner');
          if (corner) corner.style.display = 'none';
          var stage = document.getElementById('stage');
          var lastVisible = null;
          function notify() {
            var vis = !!(stage && stage.childNodes.length > 0);
            if (vis !== lastVisible) {
              lastVisible = vis;
              try { window.webkit.messageHandlers.mayphusDisplay.postMessage({ visible: vis }); } catch (e) {}
            }
          }
          if (stage && window.MutationObserver) {
            new MutationObserver(notify).observe(stage, { childList: true });
          }
          window.addEventListener('keydown', function (ev) {
            if (ev.key === 'Escape' && stage) {
              ev.preventDefault();
              stage.click();
            }
          }, true);
          notify();
        })();
        """
        contentController.addUserScript(
            WKUserScript(source: overlayJS, injectionTime: .atDocumentEnd, forMainFrameOnly: true)
        )

        webView.setValue(false, forKey: "drawsBackground")
        webView.autoresizingMask = [.width, .height]
        window.contentView = webView

        if let url = URL(string: "\(config.baseURL)/") {
            webView.load(URLRequest(url: url))
        }
        startSSE()
    }

    deinit {
        sseTask?.cancel()
        webView.configuration.userContentController.removeScriptMessageHandler(forName: "mayphusDisplay")
    }

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.name == "mayphusDisplay",
              let body = message.body as? [String: Any],
              let visible = body["visible"] as? Bool else {
            return
        }
        if visible {
            show()
        } else {
            hide()
        }
    }

    func show() {
        if let screenFrame = NSScreen.main?.frame ?? NSScreen.screens.first?.frame {
            window.setFrame(screenFrame, display: true)
        }
        let changed = !isVisible
        isVisible = true
        NSApp.activate(ignoringOtherApps: true)
        window.makeKeyAndOrderFront(nil)
        if changed {
            print("display: show")
            onVisibilityChange?(true)
        }
    }

    func hide() {
        let changed = isVisible
        isVisible = false
        window.orderOut(nil)
        if changed {
            print("display: hide")
            onVisibilityChange?(false)
        }
    }

    func dismiss() {
        webView.evaluateJavaScript("var s = document.getElementById('stage'); if (s) s.click();", completionHandler: nil)
        hide()
    }

    private func startSSE() {
        sseTask?.cancel()
        let baseURL = config.baseURL
        let token = config.token
        sseTask = Task { [weak self] in
            let sessionConfig = URLSessionConfiguration.default
            sessionConfig.timeoutIntervalForRequest = .infinity
            sessionConfig.timeoutIntervalForResource = .infinity
            let session = URLSession(configuration: sessionConfig)
            defer { session.invalidateAndCancel() }

            var hadConnectedBefore = false
            while !Task.isCancelled {
                guard let url = URL(string: "\(baseURL)/api/display/events") else { return }
                var req = URLRequest(url: url)
                req.setValue("text/event-stream", forHTTPHeaderField: "Accept")
                if !token.isEmpty {
                    req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
                }

                do {
                    let (bytes, response) = try await session.bytes(for: req)
                    guard let http = response as? HTTPURLResponse, http.statusCode == 200 else {
                        let code = (response as? HTTPURLResponse)?.statusCode ?? -1
                        print("sse: HTTP \(code), retrying in 2s")
                        try? await Task.sleep(nanoseconds: 2_000_000_000)
                        continue
                    }

                    print("sse: connected \(url.absoluteString)")
                    if hadConnectedBefore {
                        await MainActor.run { [weak self] in
                            guard let self = self, let pageURL = URL(string: "\(self.config.baseURL)/") else { return }
                            print("sse: reconnected, reloading webView")
                            self.webView.load(URLRequest(url: pageURL))
                        }
                    }
                    hadConnectedBefore = true

                    for try await line in bytes.lines {
                        if Task.isCancelled { break }
                        guard line.hasPrefix("data:") else { continue }
                        let payload = line.dropFirst("data:".count).trimmingCharacters(in: .whitespaces)
                        guard !payload.isEmpty,
                              let data = payload.data(using: .utf8),
                              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
                            continue
                        }
                        if (obj["type"] as? String) == "clear_card" {
                            await MainActor.run { [weak self] in self?.dismiss() }
                        } else if obj["a2ui"] != nil {
                            await MainActor.run { [weak self] in self?.show() }
                        }
                    }
                } catch {
                    if !Task.isCancelled {
                        print("sse: disconnected (\(error.localizedDescription)), retrying in 2s")
                    }
                }

                if !Task.isCancelled {
                    try? await Task.sleep(nanoseconds: 2_000_000_000)
                }
            }
        }
    }
}

// MARK: - Voice Session (AVAudioEngine + WebSocket)

final class VoiceSession {
    private let config: AppConfig
    private let stateQueue = DispatchQueue(label: "org.mayphus.mac.voice")
    private let audioQueue = DispatchQueue(label: "org.mayphus.mac.audio")
    private var session: URLSession?
    private var ws: URLSessionWebSocketTask?
    private var engine: AVAudioEngine?
    private var playerNode: AVAudioPlayerNode?
    private var playbackFormat: AVAudioFormat?
    private var running = false
    private var stopped = false
    private(set) var isActive = false
    var onActiveChange: ((Bool) -> Void)?

    init(config: AppConfig) {
        self.config = config
    }

    func toggle() {
        if isActive {
            stop()
        } else {
            start()
        }
    }

    func start() {
        guard !isActive else { return }
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized:
            beginSession()
        case .notDetermined:
            AVCaptureDevice.requestAccess(for: .audio) { [weak self] granted in
                DispatchQueue.main.async {
                    if granted {
                        self?.beginSession()
                    } else {
                        print("voice: microphone permission denied")
                    }
                }
            }
        default:
            print("voice: microphone access denied or restricted (enable in System Settings > Privacy & Security > Microphone)")
        }
    }

    private func setActive(_ active: Bool) {
        DispatchQueue.main.async { [weak self] in
            guard let self = self else { return }
            self.isActive = active
            self.onActiveChange?(active)
        }
    }

    private func beginSession() {
        guard let url = wsVoiceURL(from: config.baseURL) else {
            print("voice: invalid MAYPHUS_URL \(config.baseURL)")
            return
        }
        stateQueue.sync {
            stopped = false
            running = true
        }
        setActive(true)
        print("voice: connecting \(url.absoluteString)")

        let urlSession = URLSession(configuration: .default)
        var req = URLRequest(url: url)
        if !config.token.isEmpty {
            req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        }
        let task = urlSession.webSocketTask(with: req)
        self.session = urlSession
        self.ws = task
        task.resume()
        task.send(.string("{\"type\":\"start\"}")) { [weak self] err in
            if let err = err {
                print("voice: failed to send start (\(err.localizedDescription))")
                self?.stop()
            }
        }
        receiveNext()
    }

    private func isRunning() -> Bool {
        stateQueue.sync { running && !stopped }
    }

    private func receiveNext() {
        guard isRunning(), let task = ws else { return }
        task.receive { [weak self] result in
            guard let self = self, self.isRunning() else { return }
            switch result {
            case .failure(let err):
                print("voice: socket closed (\(err.localizedDescription))")
                self.stop()
            case .success(let message):
                switch message {
                case .string(let text):
                    self.handleTextFrame(text)
                case .data(let data):
                    self.enqueuePlayback(data)
                @unknown default:
                    break
                }
                self.receiveNext()
            }
        }
    }

    private func handleTextFrame(_ text: String) {
        guard let data = text.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let type = obj["type"] as? String else {
            return
        }
        switch type {
        case "ready":
            let rate = (obj["ttsSampleRate"] as? NSNumber)?.doubleValue ?? 24000
            print("voice: ready (ttsSampleRate=\(Int(rate)))")
            startAudioEngine(ttsSampleRate: rate)
        case "speech_started":
            flushPlayback()
        case "tts_end":
            if (obj["interrupted"] as? Bool) == true {
                flushPlayback()
            }
        case "error":
            let msg = (obj["message"] as? String) ?? (obj["code"] as? String) ?? "unknown error"
            print("voice: server error: \(msg)")
            stop()
        default:
            break
        }
    }

    private func startAudioEngine(ttsSampleRate: Double) {
        audioQueue.async { [weak self] in
            guard let self = self, self.isRunning() else { return }
            let engine = AVAudioEngine()
            let player = AVAudioPlayerNode()
            engine.attach(player)

            do {
                try engine.inputNode.setVoiceProcessingEnabled(true)
            } catch {
                print("voice: voice processing AEC unavailable (\(error.localizedDescription)); continuing")
            }

            guard let outFmt = AVAudioFormat(
                commonFormat: .pcmFormatFloat32,
                sampleRate: ttsSampleRate,
                channels: 1,
                interleaved: false
            ) else {
                print("voice: failed to create playback audio format")
                self.stop()
                return
            }

            engine.connect(player, to: engine.mainMixerNode, format: outFmt)
            engine.prepare()

            let inputFormat = engine.inputNode.outputFormat(forBus: 0)
            guard inputFormat.sampleRate > 0, inputFormat.channelCount > 0 else {
                print("voice: invalid microphone input format")
                self.stop()
                return
            }
            guard let pcm16kFormat = AVAudioFormat(
                commonFormat: .pcmFormatInt16,
                sampleRate: 16000,
                channels: 1,
                interleaved: true
            ), let converter = AVAudioConverter(from: inputFormat, to: pcm16kFormat) else {
                print("voice: failed to create 16kHz Int16 converter")
                self.stop()
                return
            }

            engine.inputNode.installTap(onBus: 0, bufferSize: 1600, format: inputFormat) { [weak self] buffer, _ in
                guard let self = self, self.isRunning(), let task = self.ws else { return }
                let ratio = 16000.0 / inputFormat.sampleRate
                let capacity = AVAudioFrameCount(ceil(Double(buffer.frameLength) * ratio)) + 16
                guard let outBuf = AVAudioPCMBuffer(pcmFormat: pcm16kFormat, frameCapacity: capacity) else { return }

                var supplied = false
                var convError: NSError?
                converter.convert(to: outBuf, error: &convError) { _, outStatus in
                    if supplied {
                        outStatus.pointee = .noDataNow
                        return nil
                    }
                    supplied = true
                    outStatus.pointee = .haveData
                    return buffer
                }
                guard convError == nil,
                      outBuf.frameLength > 0,
                      let ptr = outBuf.int16ChannelData?.pointee else {
                    return
                }
                let byteCount = Int(outBuf.frameLength) * MemoryLayout<Int16>.size
                let data = Data(bytes: ptr, count: byteCount)
                task.send(.data(data)) { _ in }
            }

            do {
                try engine.start()
                self.engine = engine
                self.playerNode = player
                self.playbackFormat = outFmt
            } catch {
                print("voice: failed to start AVAudioEngine (\(error.localizedDescription))")
                engine.inputNode.removeTap(onBus: 0)
                self.stop()
            }
        }
    }

    private func enqueuePlayback(_ data: Data) {
        let samples = pcmInt16LEToFloat32(data)
        guard !samples.isEmpty else { return }
        audioQueue.async { [weak self] in
            guard let self = self,
                  self.isRunning(),
                  let engine = self.engine,
                  engine.isRunning,
                  let player = self.playerNode,
                  let format = self.playbackFormat,
                  let buffer = AVAudioPCMBuffer(
                      pcmFormat: format,
                      frameCapacity: AVAudioFrameCount(samples.count)
                  ),
                  let channel = buffer.floatChannelData?.pointee else {
                return
            }
            buffer.frameLength = AVAudioFrameCount(samples.count)
            samples.withUnsafeBufferPointer { src in
                if let base = src.baseAddress {
                    channel.update(from: base, count: samples.count)
                }
            }
            player.scheduleBuffer(buffer, completionHandler: nil)
            if !player.isPlaying {
                player.play()
            }
        }
    }

    private func flushPlayback() {
        audioQueue.async { [weak self] in
            guard let self = self,
                  self.isRunning(),
                  let engine = self.engine,
                  engine.isRunning,
                  let player = self.playerNode else {
                return
            }
            player.stop()
            player.play()
        }
    }

    func stop() {
        let shouldStop: Bool = stateQueue.sync {
            if stopped { return false }
            stopped = true
            running = false
            return true
        }
        guard shouldStop else { return }
        print("voice: stopping")

        if let task = ws {
            task.send(.string("{\"type\":\"stop\"}")) { _ in }
            task.cancel(with: .goingAway, reason: nil)
        }
        ws = nil
        session?.invalidateAndCancel()
        session = nil

        audioQueue.async { [weak self] in
            guard let self = self else { return }
            if let engine = self.engine {
                engine.inputNode.removeTap(onBus: 0)
                self.playerNode?.stop()
                engine.stop()
            }
            self.playerNode = nil
            self.engine = nil
            self.playbackFormat = nil
        }
        setActive(false)
    }
}

// MARK: - AppDelegate & Menu Bar

final class AppDelegate: NSObject, NSApplicationDelegate, NSMenuDelegate {
    private let config = AppConfig.fromEnv()
    private var activity: NSObjectProtocol?
    private var display: DisplayOverlay!
    private var voice: VoiceSession!
    private var statusItem: NSStatusItem!
    private var menu: NSMenu!
    private var voiceMenuItem: NSMenuItem!
    private var dismissMenuItem: NSMenuItem!
    private var permissionMenuItem: NSMenuItem!
    private var globalMonitor: Any?
    private var localMonitor: Any?
    private var fnTracker = FnTapTracker()

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory)
        activity = ProcessInfo.processInfo.beginActivity(
            options: .userInitiatedAllowingIdleSystemSleep,
            reason: "Mayphus voice and display"
        )

        display = DisplayOverlay(config: config)
        voice = VoiceSession(config: config)

        display.onVisibilityChange = { [weak self] _ in
            self?.refreshUI()
        }
        voice.onActiveChange = { [weak self] _ in
            self?.refreshUI()
        }

        setupMenuBar()
        installEventMonitors()
        refreshUI()
        print("mayphus-mac: ready (url=\(config.baseURL))")
    }

    func applicationWillTerminate(_ notification: Notification) {
        voice?.stop()
        if let m = globalMonitor { NSEvent.removeMonitor(m) }
        if let m = localMonitor { NSEvent.removeMonitor(m) }
        if let a = activity { ProcessInfo.processInfo.endActivity(a) }
    }

    private func hasGlobalInputPermission() -> Bool {
        AXIsProcessTrusted() || CGPreflightListenEventAccess()
    }

    private func setupMenuBar() {
        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        menu = NSMenu()
        menu.delegate = self

        voiceMenuItem = NSMenuItem(title: "Start Voice (Fn)", action: #selector(toggleVoice), keyEquivalent: "")
        voiceMenuItem.target = self
        menu.addItem(voiceMenuItem)

        dismissMenuItem = NSMenuItem(title: "Dismiss Display (Esc)", action: #selector(dismissDisplay), keyEquivalent: "")
        dismissMenuItem.target = self
        menu.addItem(dismissMenuItem)

        let settingsItem = NSMenuItem(title: "Open Settings...", action: #selector(openSettings), keyEquivalent: "")
        settingsItem.target = self
        menu.addItem(settingsItem)

        permissionMenuItem = NSMenuItem(title: "Grant Global Fn Permission...", action: #selector(requestPermission), keyEquivalent: "")
        permissionMenuItem.target = self
        menu.addItem(permissionMenuItem)

        menu.addItem(NSMenuItem.separator())

        let quitItem = NSMenuItem(title: "Quit Mayphus", action: #selector(quitApp), keyEquivalent: "q")
        quitItem.target = self
        menu.addItem(quitItem)

        statusItem.menu = menu
    }

    func menuWillOpen(_ menu: NSMenu) {
        refreshUI()
    }

    private func refreshUI() {
        let symbolName: String
        let toolTip: String
        if voice.isActive {
            symbolName = "waveform"
            toolTip = "Mayphus — Voice Active"
        } else if !hasGlobalInputPermission() {
            symbolName = "exclamationmark.triangle"
            toolTip = "Mayphus — Grant Input Monitoring / Accessibility for global Fn"
        } else {
            symbolName = "circle"
            toolTip = "Mayphus — Ready"
        }
        if let button = statusItem.button {
            let img = NSImage(systemSymbolName: symbolName, accessibilityDescription: toolTip)
            img?.isTemplate = true
            button.image = img
            button.toolTip = toolTip
        }
        voiceMenuItem.title = voice.isActive ? "Stop Voice (Fn)" : "Start Voice (Fn)"
        dismissMenuItem.isEnabled = display.isVisible
        permissionMenuItem.isHidden = hasGlobalInputPermission()
    }

    private func handleEvent(_ event: NSEvent, consumeEsc: Bool) -> Bool {
        switch event.type {
        case .keyDown:
            fnTracker.onKeyDown()
            if event.keyCode == 53 && display.isVisible {
                display.dismiss()
                return consumeEsc
            }
        case .flagsChanged:
            let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
            let hasFn = flags.contains(.function)
            let otherMask: NSEvent.ModifierFlags = [.shift, .control, .option, .command]
            let hasOtherMod = !flags.intersection(otherMask).isEmpty
            if fnTracker.onFlagsChanged(hasFn: hasFn, hasOtherMod: hasOtherMod, now: ProcessInfo.processInfo.systemUptime) {
                voice.toggle()
            }
        default:
            break
        }
        return false
    }

    private func installEventMonitors() {
        globalMonitor = NSEvent.addGlobalMonitorForEvents(matching: [.flagsChanged, .keyDown]) { [weak self] event in
            DispatchQueue.main.async {
                _ = self?.handleEvent(event, consumeEsc: false)
            }
        }
        localMonitor = NSEvent.addLocalMonitorForEvents(matching: [.flagsChanged, .keyDown]) { [weak self] event in
            if self?.handleEvent(event, consumeEsc: true) == true {
                return nil
            }
            return event
        }
    }

    @objc private func toggleVoice() {
        voice.toggle()
    }

    @objc private func dismissDisplay() {
        display.dismiss()
    }

    @objc private func openSettings() {
        if let url = URL(string: "\(config.baseURL)/#settings") {
            NSWorkspace.shared.open(url)
        }
    }

    @objc private func requestPermission() {
        _ = CGRequestListenEventAccess()
        let key = kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String
        _ = AXIsProcessTrustedWithOptions([key: true] as CFDictionary)
        refreshUI()
    }

    @objc private func quitApp() {
        NSApp.terminate(nil)
    }
}

// MARK: - Entry Point

setbuf(stdout, nil)
setbuf(stderr, nil)

if CommandLine.arguments.contains("--self-test") {
    exit(runSelfTests())
}

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.run()
