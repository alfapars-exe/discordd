# Microsoft's own podspec of the same name and version downloads from a host whose
# certificate is not valid for it (December 2026). This is the same library from
# Microsoft's NuGet package, held to its checksum.
Pod::Spec.new do |s|
  s.name = 'onnxruntime-c'
  s.version = '1.30.0'
  s.summary = 'ONNX Runtime'
  s.homepage = 'https://github.com/microsoft/onnxruntime'
  s.license = { :type => 'MIT', :file => 'LICENSE' }
  s.author = 'Microsoft'
  s.source = {
    :http => 'https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime/1.30.0/microsoft.ml.onnxruntime.1.30.0.nupkg',
    :type => :zip,
    :sha256 => '30df119bd9164eaa187666d93147448fdd4a9a1a3caf83f1505daf7af2d1c5d2',
  }
  s.prepare_command = 'unzip -q runtimes/ios/native/onnxruntime.xcframework.zip'
  s.platforms = { :ios => '15.1' }
  s.vendored_frameworks = 'onnxruntime.xcframework'
  s.static_framework = true
  s.frameworks = 'CoreFoundation', 'Foundation', 'Network', 'Security', 'SystemConfiguration', 'UIKit'
  s.weak_frameworks = 'CoreML'
  s.libraries = 'c++'
end
