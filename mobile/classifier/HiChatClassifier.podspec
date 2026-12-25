Pod::Spec.new do |s|
  s.name = 'HiChatClassifier'
  s.version = '0.1.0'
  s.summary = 'The picture classifier of the HiChat phone app'
  s.homepage = 'https://github.com/alfapars-exe/discordd'
  s.license = 'AGPL-3.0-only'
  s.author = 'HiChat'
  s.source = { :path => '.' }
  s.platforms = { :ios => min_ios_version_supported }
  s.source_files = 'ios/*.{h,mm}'
  # Made by the Podfile, see convert.mjs.
  s.resources = 'models/*.onnx'
  s.frameworks = 'Accelerate', 'CoreGraphics', 'ImageIO'
  s.dependency 'onnxruntime-objc', '1.30.0'
  install_modules_dependencies(s)
end
