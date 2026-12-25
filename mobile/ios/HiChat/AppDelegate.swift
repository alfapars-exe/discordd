import AVFoundation
import UIKit
import livekit_react_native

@main
class AppDelegate: UIResponder, UIApplicationDelegate {
  func application(
    _ application: UIApplication,
    didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
  ) -> Bool {
    // Before anything of React Native.
    LivekitReactNative.setup()
    // Short sounds mix with other apps' music; a call sets its own category.
    try? AVAudioSession.sharedInstance().setCategory(.ambient)
    return true
  }
}
