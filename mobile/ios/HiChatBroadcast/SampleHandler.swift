import CoreImage
import Darwin
import ImageIO
import ReplayKit

/// Records the whole screen while the person shares it. Each picture goes to the app
/// through a socket in the folder both share, in the form that LKRNScreenCapturer of
/// @livekit/react-native-webrtc reads: an HTTP response with a JPEG and its size.
class SampleHandler: RPBroadcastSampleHandler {
  private static let group = "group.net.mqvi.app"
  private static let longestSide: CGFloat = 1920
  /// The app reads up to 10 KiB at once; a shorter message would swallow a part of the next.
  private static let shortestBody = 20 * 1024

  /// Everything below is touched on this queue only.
  private let queue = DispatchQueue(label: "net.mqvi.app.broadcast", qos: .userInitiated)
  private let context = CIContext(options: [.cacheIntermediates: false])
  private var descriptor: Int32 = -1
  private var watch: DispatchSourceRead?
  private var over = false

  /// One picture at a time: an extension has little memory, and a late picture is of no use.
  private let idle = DispatchSemaphore(value: 1)

  override func broadcastStarted(withSetupInfo setupInfo: [String: NSObject]?) {
    queue.async { self.reach(until: Date().addingTimeInterval(10)) }
    // The app opens the socket when it hears this (ScreenBroadcast.m).
    CFNotificationCenterPostNotification(
      CFNotificationCenterGetDarwinNotifyCenter(),
      CFNotificationName("net.mqvi.app.broadcast.started" as CFString), nil, nil, true)
  }

  override func broadcastFinished() {
    queue.async { self.letGo() }
  }

  override func processSampleBuffer(
    _ sampleBuffer: CMSampleBuffer, with sampleBufferType: RPSampleBufferType
  ) {
    guard sampleBufferType == .video, idle.wait(timeout: .now()) == .success else { return }
    queue.async {
      autoreleasepool { self.send(sampleBuffer) }
      self.idle.signal()
    }
  }

  // MARK: The way to the app

  private func reach(until deadline: Date) {
    if over { return }
    if let descriptor = connect() {
      self.descriptor = descriptor
      // The app never writes: something to read means that it has closed its end.
      let watch = DispatchSource.makeReadSource(fileDescriptor: descriptor, queue: queue)
      watch.setEventHandler { [weak self] in self?.end(started: true) }
      watch.setCancelHandler { Darwin.close(descriptor) }
      self.watch = watch
      watch.resume()
    } else if Date() < deadline {
      queue.asyncAfter(deadline: .now() + 0.1) { self.reach(until: deadline) }
    } else {
      end(started: false)
    }
  }

  private func connect() -> Int32? {
    let files = FileManager.default
    guard
      let path = files.containerURL(forSecurityApplicationGroupIdentifier: Self.group)?
        .appendingPathComponent("rtc_SSFD").path
    else { return nil }
    var address = sockaddr_un()
    address.sun_family = sa_family_t(AF_UNIX)
    guard path.utf8.count < MemoryLayout.size(ofValue: address.sun_path) else { return nil }
    withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: path.utf8) }

    let descriptor = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
    guard descriptor >= 0 else { return nil }
    // A closed socket is an error of write(), not the end of this process.
    var on: Int32 = 1
    setsockopt(descriptor, SOL_SOCKET, SO_NOSIGPIPE, &on, socklen_t(MemoryLayout<Int32>.size))
    // An app that stopped reading without closing its end counts as gone.
    var patience = timeval(tv_sec: 5, tv_usec: 0)
    setsockopt(
      descriptor, SOL_SOCKET, SO_SNDTIMEO, &patience, socklen_t(MemoryLayout<timeval>.size))
    let result = withUnsafePointer(to: address) { pointer in
      pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) {
        Darwin.connect(descriptor, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
      }
    }
    if result == 0 { return descriptor }
    Darwin.close(descriptor)
    return nil
  }

  private func letGo() {
    over = true
    descriptor = -1
    watch?.cancel()
    watch = nil
  }

  /// Ends the recording from this side. iOS shows the reason to the person.
  private func end(started: Bool) {
    if over { return }
    letGo()
    let turkish = Locale.preferredLanguages.first?.hasPrefix("tr") == true
    let reason =
      started
      ? (turkish ? "Ekran paylaşımı bitti." : "Screen sharing has ended.")
      : (turkish
        ? "Ekranını paylaşmak için HiChat'te bir ses kanalına veya aramaya katıl ve paylaşımı oradan başlat."
        : "To share your screen, join a voice channel or a call in HiChat and start sharing there.")
    finishBroadcastWithError(
      NSError(
        domain: "net.mqvi.app.broadcast", code: started ? 1 : 2,
        userInfo: [NSLocalizedDescriptionKey: reason]))
  }

  // MARK: Pictures

  private func send(_ sample: CMSampleBuffer) {
    guard descriptor >= 0, let pixels = CMSampleBufferGetImageBuffer(sample) else { return }
    let full = CIImage(cvPixelBuffer: pixels)
    let scale = min(1, Self.longestSide / max(full.extent.width, full.extent.height))
    // Video needs even sides.
    let width = Int(full.extent.width * scale) & ~1
    let height = Int(full.extent.height * scale) & ~1
    let picture = full.transformed(by: CGAffineTransform(scaleX: scale, y: scale))
      .cropped(to: CGRect(x: 0, y: 0, width: width, height: height))
    let quality = CIImageRepresentationOption(
      rawValue: kCGImageDestinationLossyCompressionQuality as String)
    guard
      var body = context.jpegRepresentation(
        of: picture, colorSpace: CGColorSpaceCreateDeviceRGB(), options: [quality: 0.8])
    else { return }
    // A reader of JPEG ignores what follows its end mark.
    if body.count < Self.shortestBody {
      body.append(Data(count: Self.shortestBody - body.count))
    }
    let orientation =
      CMGetAttachment(
        sample, key: RPVideoSampleOrientationKey as CFString, attachmentModeOut: nil) as? NSNumber
    let head = [
      "HTTP/1.1 200 OK",
      "Content-Length: \(body.count)",
      "Buffer-Width: \(width)",
      "Buffer-Height: \(height)",
      "Buffer-Orientation: \(orientation?.uint32Value ?? CGImagePropertyOrientation.up.rawValue)",
    ].joined(separator: "\r\n")
    if !write(Data((head + "\r\n\r\n").utf8) + body) { end(started: true) }
  }

  private func write(_ data: Data) -> Bool {
    data.withUnsafeBytes { bytes in
      var sent = 0
      while sent < bytes.count {
        let count = Darwin.write(
          descriptor, bytes.baseAddress! + sent, bytes.count - sent)
        if count > 0 {
          sent += count
        } else if errno != EINTR {
          return false
        }
      }
      return true
    }
  }
}
